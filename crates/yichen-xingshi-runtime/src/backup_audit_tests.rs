use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use yichen_contracts::{JobQueueLimits, TaskProgress, TraceContext};
use yichen_jobs::{PostgresJobQueue, job_migration_set};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;

use crate::{
    BackupRequest, ClaimPeriodDisposition, ClaimPeriodRequest, FinishStepRequest,
    FormalBarrierKind, FormalExecutionLeaseFence, FormalMemoryM01PageEntry,
    FormalMemoryM01PageRequest, FormalRunRecord, FormalRunStatus, FormalStepKind, FormalStepStatus,
    FormalTaskKind, IncrementalBackupCreateDisposition, OrganizerWriteLeaseRequest,
    OrganizerWriteScope, PostgresXingshiFormalStore, RecordBarrierRequest, StartStepRequest,
    UpsertFormalSettingsRequest, XINGSHI_FORMAL_BINDING_PROFILE_ID, XingshiFormalErrorKind,
    XingshiJsonlBackupService, beichen_governance_migration_set, enqueue_formal_job,
    xingshi_formal_migration_set,
};

const JOB: &str = "xjob_8a0296b14155768af81cac58a3ea94f9";
const WORKSPACE: &str = "workspace-audit-only";

fn entry(seq: u64) -> FormalMemoryM01PageEntry {
    let information_id = format!("audit-information-{seq}");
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
            "received_at": "2026-08-30T08:00:00+08:00", "experience_order": seq,
            "path": {"ingress_domain": "external_channel", "stable_endpoint": "qq:room", "activity_scope": "room"},
            "actor": {"kind": "human", "channel_account_id": "test-user"},
            "target": {"kind": "direct_session", "target_id": "target", "thread_id": "thread"},
            "audience": {"visibility": "direct", "channel_account_ids": ["test-user"]},
            "content": [{"kind": "text", "part_id": "p1", "text": "ordinary conversation"}],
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

fn internal(entry: &mut FormalMemoryM01PageEntry) {
    entry.inline_snapshot["path"] = json!({"ingress_domain": "system_internal", "stable_endpoint": "module:xingshi_graph", "activity_scope": format!("activity:{JOB}")});
}

fn marker() -> Value {
    json!({"namespace": "beichen.xingshi", "type_name": "formal_audit", "version": "1", "visibility": "fact_only", "value": {"job_id": JOB}})
}

fn child(seq: u64, category: &str, direction: &str, proof: [&str; 4]) -> FormalMemoryM01PageEntry {
    let mut value = entry(seq);
    internal(&mut value);
    value.inline_snapshot["extensions"] = json!([marker()]);
    value.inline_snapshot["category"] = json!(category);
    value.inline_snapshot["direction"] = json!(direction);
    value.inline_snapshot["received_at"] = Value::Null;
    value.inline_snapshot[if direction == "outbound" {
        "sent_at"
    } else {
        "observed_at"
    }] = json!("2026-08-30T08:00:00+08:00");
    value.inline_snapshot["source_proof"] = json!({"adapter": proof[0], "connector_id": proof[1], "protocol": proof[2], "normalization_version": proof[3]});
    value.inline_snapshot["relations"] = json!([{"kind": "reply", "reference_id": "audit-information-1", "reference_revision": format!("{:064x}", 1)}]);
    value
}

const INCREMENTAL_BACKUP_WORKSPACE: &str = "workspace-incremental-backup-audit";

fn claim_incremental_backup_run(
    store: &PostgresXingshiFormalStore,
    suffix: &str,
    period_key: &str,
    now_unix_ms: u64,
) -> FormalRunRecord {
    let result = store
        .claim_period(ClaimPeriodRequest {
            run_id: format!("incremental-backup-run-{suffix}"),
            job_id: format!("incremental-backup-job-{suffix}"),
            workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(),
            task_kind: FormalTaskKind::MonthlyBackup,
            period_key: period_key.to_owned(),
            trigger_kind: "manual".to_owned(),
            timezone_name: "UTC".to_owned(),
            window_start_unix_ms: now_unix_ms,
            window_end_exclusive_unix_ms: now_unix_ms + 1,
            graph_id: "incremental-backup-audit".to_owned(),
            graph_hash: "1".repeat(64),
            binding_version: 1,
            prompt_bundle_hash: "2".repeat(64),
            output_contract_version: 1,
            route: json!({"channel_id": "audit", "model_id": "test", "generation": 1}),
            source_selection: None,
            supersession_kind: None,
            supersedes_run_id: None,
            source_fingerprint_sha256: None,
            now_unix_ms,
        })
        .expect("claim incremental backup period");
    assert_eq!(result.disposition, ClaimPeriodDisposition::Claimed);
    result.run
}

pub(super) fn claim_incremental_backup_step(
    store: &PostgresXingshiFormalStore,
    queue: &PostgresJobQueue,
    run: &FormalRunRecord,
    worker_id: &str,
    now_unix_ms: u64,
    trace_seed: u64,
) -> FormalExecutionLeaseFence {
    let trace = TraceContext::root(format!("{trace_seed:032x}"), format!("{trace_seed:016x}"))
        .expect("trace");
    enqueue_formal_job(queue, run, trace, "incremental-backup-audit", now_unix_ms)
        .expect("enqueue incremental backup job");
    let limits = JobQueueLimits {
        max_concurrent: 1,
        lease_duration_ms: 600_000,
    };
    let preflight = queue
        .claim(worker_id, now_unix_ms + 1, &limits)
        .expect("claim preflight")
        .expect("preflight lease");
    assert_eq!(
        preflight.job.current_step_id.as_deref(),
        Some("01-preflight")
    );
    let preflight_fence = FormalExecutionLeaseFence {
        job_id: run.job_id.clone(),
        worker_id: worker_id.to_owned(),
        step_id: "01-preflight".to_owned(),
        step_kind: FormalStepKind::Preflight,
        attempt: preflight
            .job
            .steps
            .iter()
            .find(|step| step.step_id == "01-preflight")
            .expect("preflight step")
            .attempt,
    };
    let input_sha256 = "3".repeat(64);
    store
        .start_step_fenced(
            StartStepRequest {
                run_id: run.run_id.clone(),
                step_id: preflight_fence.step_id.clone(),
                step_kind: FormalStepKind::Preflight,
                attempt: preflight_fence.attempt,
                input_sha256: input_sha256.clone(),
                input_artifact_refs: vec![],
                now_unix_ms: now_unix_ms + 1,
            },
            &preflight_fence,
        )
        .expect("start preflight");
    store
        .finish_step_fenced(
            FinishStepRequest {
                run_id: run.run_id.clone(),
                step_id: preflight_fence.step_id.clone(),
                attempt: preflight_fence.attempt,
                input_sha256: input_sha256.clone(),
                status: FormalStepStatus::Completed,
                output_sha256: Some("4".repeat(64)),
                output_artifact_ref: Some("incremental-preflight".to_owned()),
                beichen_run_id: None,
                error_code: None,
                now_unix_ms: now_unix_ms + 2,
            },
            &preflight_fence,
        )
        .expect("finish preflight");
    queue
        .complete_step(
            &run.job_id,
            worker_id,
            now_unix_ms + 2,
            TaskProgress::new(1, Some(3), None).expect("preflight progress"),
        )
        .expect("complete preflight");
    let backup = queue
        .claim(worker_id, now_unix_ms + 3, &limits)
        .expect("claim backup")
        .expect("backup lease");
    assert_eq!(backup.job.current_step_id.as_deref(), Some("02-backup"));
    let step = backup
        .job
        .steps
        .iter()
        .find(|step| step.step_id == "02-backup")
        .expect("backup step");
    let fence = FormalExecutionLeaseFence {
        job_id: run.job_id.clone(),
        worker_id: worker_id.to_owned(),
        step_id: "02-backup".to_owned(),
        step_kind: FormalStepKind::Backup,
        attempt: step.attempt,
    };
    store
        .start_step_fenced(
            StartStepRequest {
                run_id: run.run_id.clone(),
                step_id: fence.step_id.clone(),
                step_kind: FormalStepKind::Backup,
                attempt: fence.attempt,
                input_sha256,
                input_artifact_refs: vec![],
                now_unix_ms: now_unix_ms + 3,
            },
            &fence,
        )
        .expect("start backup");
    fence
}

pub(super) fn finalize_incremental_backup_run(
    store: &PostgresXingshiFormalStore,
    queue: &PostgresJobQueue,
    run: &FormalRunRecord,
    backup_fence: &FormalExecutionLeaseFence,
    now_unix_ms: u64,
) {
    store
        .record_barrier_fenced(
            RecordBarrierRequest {
                run_id: run.run_id.clone(),
                barrier_id: "backup-verified".to_owned(),
                barrier_kind: FormalBarrierKind::BackupVerified,
                status: crate::BarrierStatus::Satisfied,
                evidence: json!({"kind": "incremental_backup_audit"}),
                now_unix_ms,
            },
            backup_fence,
        )
        .expect("record backup barrier");
    store
        .finish_step_fenced(
            FinishStepRequest {
                run_id: run.run_id.clone(),
                step_id: backup_fence.step_id.clone(),
                attempt: backup_fence.attempt,
                input_sha256: "3".repeat(64),
                status: FormalStepStatus::Completed,
                output_sha256: Some("5".repeat(64)),
                output_artifact_ref: Some("incremental-backup".to_owned()),
                beichen_run_id: None,
                error_code: None,
                now_unix_ms: now_unix_ms + 1,
            },
            backup_fence,
        )
        .expect("finish backup");
    let limits = JobQueueLimits {
        max_concurrent: 1,
        lease_duration_ms: 600_000,
    };
    queue
        .complete_step(
            &run.job_id,
            &backup_fence.worker_id,
            now_unix_ms + 2,
            TaskProgress::new(2, Some(3), None).expect("backup progress"),
        )
        .expect("complete backup queue step");
    let finalize_worker = "incremental-worker-finalize";
    let finalize_lease = queue
        .claim(finalize_worker, now_unix_ms + 3, &limits)
        .expect("claim finalize")
        .expect("finalize lease");
    assert_eq!(
        finalize_lease.job.current_step_id.as_deref(),
        Some("03-finalize")
    );
    let finalize_fence = FormalExecutionLeaseFence {
        job_id: run.job_id.clone(),
        worker_id: finalize_worker.to_owned(),
        step_id: "03-finalize".to_owned(),
        step_kind: FormalStepKind::Finalize,
        attempt: finalize_lease
            .job
            .steps
            .iter()
            .find(|step| step.step_id == "03-finalize")
            .expect("finalize step")
            .attempt,
    };
    store
        .start_step_fenced(
            StartStepRequest {
                run_id: run.run_id.clone(),
                step_id: finalize_fence.step_id.clone(),
                step_kind: FormalStepKind::Finalize,
                attempt: finalize_fence.attempt,
                input_sha256: "6".repeat(64),
                input_artifact_refs: vec![],
                now_unix_ms: now_unix_ms + 3,
            },
            &finalize_fence,
        )
        .expect("start finalize");
    store
        .finalize_run_fenced(
            &run.run_id,
            FormalRunStatus::Completed,
            json!({"kind": "incremental_backup_audit"}),
            &finalize_fence,
            now_unix_ms + 4,
        )
        .expect("finalize run");
    queue
        .complete_step(
            &run.job_id,
            finalize_worker,
            now_unix_ms + 5,
            TaskProgress::new(3, Some(3), None).expect("finalize progress"),
        )
        .expect("complete finalize queue step");
}

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME; creates an isolated PostgreSQL cluster"]
fn incremental_backup_appends_after_zero_change_baseline_delta() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_millis() as u64;
    let root = std::env::temp_dir().join(format!(
        "yichen-incremental-backup-audit-{}-{now}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).expect("temporary root");
    let root = root.canonicalize().expect("canonical temporary root");
    let credential = BootstrapCredential::from_secret("a".repeat(64)).expect("credential");
    PostgresClusterInitializer::new(&runtime, root.join("cluster"))
        .expect("initializer")
        .initialize(&credential)
        .expect("initialize cluster");
    let mut manager =
        PostgresProcessManager::new(&runtime, root.join("cluster"), credential).expect("manager");
    manager.start().expect("start cluster");
    let catalog = manager.database_catalog().expect("catalog");
    let key = WorkspaceDatabaseKey::new("8".repeat(32)).expect("database key");
    let target = DatabaseTarget::workspace(&key);
    catalog.ensure_workspace_database(&key).expect("database");
    catalog
        .apply_migrations(&target, &job_migration_set().expect("job migrations"))
        .expect("apply job migrations");
    catalog
        .apply_migrations(
            &target,
            &xingshi_formal_migration_set().expect("xingshi migrations"),
        )
        .expect("apply xingshi migrations");
    catalog
        .apply_migrations(
            &target,
            &beichen_governance_migration_set().expect("governance migrations"),
        )
        .expect("apply governance migrations");
    let store = PostgresXingshiFormalStore::new(catalog.connect(&target).expect("store client"));
    let queue = PostgresJobQueue::new(catalog.connect(&target).expect("queue client"));
    let backup = XingshiJsonlBackupService::new(
        catalog.connect(&target).expect("backup client"),
        &root.join("backups"),
        "incremental-backup-audit",
    )
    .expect("backup service");
    store
        .upsert_settings(UpsertFormalSettingsRequest {
            workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(),
            enabled: true,
            timezone_name: "UTC".to_owned(),
            binding_profile_id: XINGSHI_FORMAL_BINDING_PROFILE_ID.to_owned(),
            expected_revision: None,
            now_unix_ms: now,
        })
        .expect("settings");

    let baseline_run = claim_incremental_backup_run(&store, "baseline", "2026-08", now + 10);
    let baseline_fence = claim_incremental_backup_step(
        &store,
        &queue,
        &baseline_run,
        "incremental-worker-baseline",
        now + 20,
        1,
    );
    let baseline_result = backup.create_incremental_backup_fenced(
        BackupRequest {
            backup_id: "xbackup_incremental_backup_audit_baseline".to_owned(),
            run_id: baseline_run.run_id.clone(),
            workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(),
            period_key: baseline_run.period_key.clone(),
            created_at_unix_ms: baseline_run.created_at_unix_ms,
        },
        &baseline_fence,
        baseline_run.created_at_unix_ms,
    );
    let baseline = match baseline_result {
        Ok(receipt) => receipt,
        Err(error) => {
            let mut inspect = catalog.connect(&target).expect("failure inspection client");
            let ledger = inspect
                .query(
                    "SELECT change_seq, table_name, operation, row_key,
                            row_json ->> 'run_id' AS run_id
                     FROM yichen_xingshi.backup_change_ledger
                     WHERE workspace_id = $1 ORDER BY change_seq",
                    &[&INCREMENTAL_BACKUP_WORKSPACE],
                )
                .expect("read failure ledger")
                .into_iter()
                .map(|row| {
                    (
                        row.get::<_, i64>("change_seq"),
                        row.get::<_, String>("table_name"),
                        row.get::<_, String>("operation"),
                        row.get::<_, String>("row_key"),
                        row.get::<_, Option<String>>("run_id"),
                    )
                })
                .collect::<Vec<_>>();
            let receipts = inspect
                .query(
                    "SELECT backup_id, run_id FROM yichen_xingshi.backup_receipts
                     WHERE workspace_id = $1",
                    &[&INCREMENTAL_BACKUP_WORKSPACE],
                )
                .expect("read failure receipts")
                .into_iter()
                .map(|row| {
                    (
                        row.get::<_, String>("backup_id"),
                        row.get::<_, String>("run_id"),
                    )
                })
                .collect::<Vec<_>>();
            let snapshot_rows = super::current_backup_specs()
                .expect("snapshot specs")
                .into_iter()
                .map(|spec| {
                    inspect
                        .query(spec.query, &[&INCREMENTAL_BACKUP_WORKSPACE])
                        .expect("read snapshot rows")
                        .into_iter()
                        .map(|row| {
                            let key = row.get::<_, String>("backup_key");
                            let payload = row.get::<_, String>("payload");
                            let value = serde_json::from_str(&payload).ok();
                            (
                                spec.table_name,
                                key.clone(),
                                super::validate_backup_logical_key(&key).is_ok(),
                                value.is_some(),
                                value.as_ref().is_some_and(|value| {
                                    super::row_is_owned_by_run(value, &baseline_run.run_id)
                                }),
                            )
                        })
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>();
            panic!(
                "baseline delta failed: {error:?}; ledger={ledger:?}; receipts={receipts:?}; snapshot_rows={snapshot_rows:?}"
            );
        }
    };
    assert_eq!(
        baseline.disposition,
        IncrementalBackupCreateDisposition::BaselineAndAppended
    );
    assert_eq!(baseline.manifest.change_count, 0);
    assert_eq!(
        baseline.manifest.first_change_seq,
        baseline.manifest.last_change_seq
    );
    finalize_incremental_backup_run(&store, &queue, &baseline_run, &baseline_fence, now + 40);

    let memory_lease_id = "incremental-memory-ingest";
    store
        .acquire_organizer_write_lease(OrganizerWriteLeaseRequest {
            workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(),
            lease_id: memory_lease_id.to_owned(),
            holder_id: "incremental-backup-audit".to_owned(),
            scope: OrganizerWriteScope::FormalMemory,
            lease_duration_ms: 60_000,
            now_unix_ms: now + 50,
        })
        .expect("acquire formal memory lease")
        .expect("formal memory lease acquired");
    let inserted_memory = store
        .ingest_formal_memory_page(FormalMemoryM01PageRequest {
            workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(),
            write_lease_id: memory_lease_id.to_owned(),
            source_cursor: 0,
            next_source_cursor: 1,
            source_high_watermark: 1,
            entries: vec![entry(1)],
            ingested_at_unix_ms: now + 60,
        })
        .expect("write a formal-memory partition row after the anchor");
    assert_eq!(inserted_memory.formal_memory_inserted_count, 1);
    let ledger_table = catalog
        .connect(&target)
        .expect("formal-memory ledger inspection client")
        .query_one(
            "SELECT table_name
             FROM yichen_xingshi.backup_change_ledger
             WHERE workspace_id = $1
               AND table_name = 'formal_memory_records'
             ORDER BY change_seq DESC
             LIMIT 1",
            &[&INCREMENTAL_BACKUP_WORKSPACE],
        )
        .expect("formal-memory logical trigger ledger entry")
        .get::<_, String>("table_name");
    assert_eq!(ledger_table, "formal_memory_records");

    let appended_run = claim_incremental_backup_run(&store, "append", "2026-09", now + 100);
    let appended_fence = claim_incremental_backup_step(
        &store,
        &queue,
        &appended_run,
        "incremental-worker-append",
        now + 110,
        2,
    );
    let concurrent_run =
        claim_incremental_backup_run(&store, "concurrent-nonterminal", "2026-10", now + 115);
    let appended_request = BackupRequest {
        backup_id: "xbackup_incremental_backup_audit_append".to_owned(),
        run_id: appended_run.run_id.clone(),
        workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(),
        period_key: appended_run.period_key.clone(),
        created_at_unix_ms: appended_run.created_at_unix_ms,
    };
    let baseline_cursor = baseline.manifest.last_change_seq;
    let appended_segment_path = root
        .join("backups")
        .join(super::incremental_segment_id(&appended_request));
    for (index, status) in ["pending", "running", "blocked"].into_iter().enumerate() {
        if index > 0 {
            catalog
                .connect(&target)
                .expect("nonterminal transition client")
                .execute(
                    "UPDATE yichen_xingshi.formal_runs
                     SET status = $2, revision = revision + 1,
                         updated_at_unix_ms = updated_at_unix_ms + 1
                     WHERE run_id = $1",
                    &[&concurrent_run.run_id, &status],
                )
                .expect("move concurrent run through nonterminal states");
        }
        let error = backup
            .create_incremental_backup_fenced(
                appended_request.clone(),
                &appended_fence,
                appended_run.created_at_unix_ms,
            )
            .expect_err("incremental export must reject other nonterminal runs");
        assert_eq!(error.kind(), XingshiFormalErrorKind::InvalidTransition);
        let mut inspect = catalog
            .connect(&target)
            .expect("rejected append inspection client");
        let cursor = inspect
            .query_one(
                "SELECT last_change_seq
                 FROM yichen_xingshi.incremental_backup_cursors
                 WHERE workspace_id = $1",
                &[&INCREMENTAL_BACKUP_WORKSPACE],
            )
            .expect("read cursor after rejected append")
            .get::<_, i64>("last_change_seq");
        assert_eq!(
            u64::try_from(cursor).expect("cursor is nonnegative"),
            baseline_cursor
        );
        let segment_exists = inspect
            .query_one(
                "SELECT EXISTS (
                     SELECT 1 FROM yichen_xingshi.incremental_backup_segments
                     WHERE workspace_id = $1 AND run_id = $2
                 )",
                &[&INCREMENTAL_BACKUP_WORKSPACE, &appended_run.run_id],
            )
            .expect("inspect rejected segment")
            .get::<_, bool>(0);
        assert!(!segment_exists);
        assert!(!appended_segment_path.exists());
    }
    catalog
        .connect(&target)
        .expect("terminal transition client")
        .execute(
            "UPDATE yichen_xingshi.formal_runs
             SET status = 'failed', revision = revision + 1,
                 updated_at_unix_ms = updated_at_unix_ms + 1
             WHERE run_id = $1",
            &[&concurrent_run.run_id],
        )
        .expect("terminate concurrent run");
    let mut delayed_client = catalog
        .connect(&target)
        .expect("delayed ledger writer client");
    let mut delayed_transaction = delayed_client
        .transaction()
        .expect("delayed ledger writer transaction");
    let delayed_sequence = delayed_transaction
        .query_one(
            "INSERT INTO yichen_xingshi.backup_change_ledger
                (workspace_id, table_name, operation, row_key, row_json, changed_at_unix_ms)
             VALUES ($1, 'formal_settings', 'update', 'delayed-low-sequence',
                     jsonb_build_object('workspace_id', $1::text), $2)
             RETURNING change_seq",
            &[
                &INCREMENTAL_BACKUP_WORKSPACE,
                &i64::try_from(now + 120).expect("delayed timestamp fits postgres"),
            ],
        )
        .expect("allocate delayed low ledger sequence")
        .get::<_, i64>("change_seq");
    let committed_sequence = catalog
        .connect(&target)
        .expect("committed ledger writer client")
        .query_one(
            "INSERT INTO yichen_xingshi.backup_change_ledger
                (workspace_id, table_name, operation, row_key, row_json, changed_at_unix_ms)
             VALUES ($1, 'formal_settings', 'update', 'committed-high-sequence',
                     jsonb_build_object('workspace_id', $1::text), $2)
             RETURNING change_seq",
            &[
                &INCREMENTAL_BACKUP_WORKSPACE,
                &i64::try_from(now + 121).expect("committed timestamp fits postgres"),
            ],
        )
        .expect("commit the higher ledger sequence")
        .get::<_, i64>("change_seq");
    assert!(delayed_sequence < committed_sequence);
    let appended_created_at_unix_ms = appended_run.created_at_unix_ms;
    let appended = std::thread::scope(|scope| {
        let (started_sender, started_receiver) = mpsc::sync_channel(1);
        let (result_sender, result_receiver) = mpsc::sync_channel(1);
        let backup = &backup;
        let appended_fence = &appended_fence;
        let appended_request = appended_request.clone();
        scope.spawn(move || {
            started_sender.send(()).expect("signal backup start");
            let result = backup.create_incremental_backup_fenced(
                appended_request,
                appended_fence,
                appended_created_at_unix_ms,
            );
            result_sender.send(result).expect("return backup result");
        });
        started_receiver
            .recv_timeout(Duration::from_secs(1))
            .expect("backup thread starts");
        match result_receiver.recv_timeout(Duration::from_millis(300)) {
            Err(RecvTimeoutError::Timeout) => {}
            premature => {
                delayed_transaction
                    .commit()
                    .expect("release delayed ledger writer after premature result");
                panic!("backup crossed an uncommitted lower ledger sequence: {premature:?}");
            }
        }
        delayed_transaction
            .commit()
            .expect("release delayed low ledger sequence");
        result_receiver
            .recv_timeout(Duration::from_secs(10))
            .expect("backup completes after the delayed writer commits")
            .expect("append after a zero-change delta")
    });
    assert_eq!(
        appended.disposition,
        IncrementalBackupCreateDisposition::Appended
    );
    assert_eq!(
        appended.manifest.previous_segment_id.as_deref(),
        Some(baseline.segment_id.as_str())
    );
    let changes = std::fs::read_to_string(PathBuf::from(&appended.directory).join("changes.jsonl"))
        .expect("read appended change segment")
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("decode appended change"))
        .collect::<Vec<_>>();
    let change_table_names = changes
        .iter()
        .map(|change| {
            change
                .get("table_name")
                .and_then(Value::as_str)
                .expect("change table name")
        })
        .collect::<Vec<_>>();
    assert!(
        change_table_names
            .iter()
            .copied()
            .any(|table_name| table_name == "formal_memory_records")
    );
    assert!(
        change_table_names
            .iter()
            .copied()
            .all(|table_name| !table_name.starts_with("formal_memory_records_"))
    );
    let exported_row_keys = changes
        .iter()
        .filter_map(|change| change.get("row_key").and_then(Value::as_str))
        .collect::<BTreeSet<_>>();
    assert!(exported_row_keys.contains("delayed-low-sequence"));
    assert!(exported_row_keys.contains("committed-high-sequence"));
    assert!(
        appended.manifest.last_change_seq
            >= u64::try_from(committed_sequence).expect("committed sequence is nonnegative")
    );
    finalize_incremental_backup_run(&store, &queue, &appended_run, &appended_fence, now + 130);
    let mut pruning_inspect = catalog
        .connect(&target)
        .expect("pruned ledger inspection client");
    assert_eq!(
        pruning_inspect
            .query_one(
                "SELECT count(*) FROM yichen_xingshi.backup_change_ledger
                 WHERE workspace_id = $1 AND change_seq <= $2",
                &[
                    &INCREMENTAL_BACKUP_WORKSPACE,
                    &i64::try_from(appended.manifest.last_change_seq)
                        .expect("incremental cursor fits postgres"),
                ],
            )
            .expect("pruned covered ledger rows")
            .get::<_, i64>(0),
        0
    );

    // Switching the single configured backup target explicitly resets its
    // chain. The replacement target must take a full baseline from current
    // tables even though the previous target compacted its covered ledger.
    pruning_inspect
        .execute(
            "DELETE FROM yichen_xingshi.incremental_backup_cursors
             WHERE workspace_id = $1",
            &[&INCREMENTAL_BACKUP_WORKSPACE],
        )
        .expect("simulate a new backup target without an anchor");
    let new_target_root = root.join("new-target-backups");
    let new_target_backup = XingshiJsonlBackupService::new(
        catalog.connect(&target).expect("new target backup client"),
        &new_target_root,
        "incremental-backup-audit",
    )
    .expect("new target backup service");
    let new_target_run = claim_incremental_backup_run(&store, "new-target", "2026-12", now + 150);
    let new_target_fence = claim_incremental_backup_step(
        &store,
        &queue,
        &new_target_run,
        "incremental-worker-new-target",
        now + 160,
        3,
    );
    let new_target = new_target_backup
        .create_incremental_backup_fenced(
            BackupRequest {
                backup_id: "xbackup_incremental_backup_audit_new_target".to_owned(),
                run_id: new_target_run.run_id.clone(),
                workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(),
                period_key: new_target_run.period_key.clone(),
                created_at_unix_ms: new_target_run.created_at_unix_ms,
            },
            &new_target_fence,
            new_target_run.created_at_unix_ms,
        )
        .expect("new target creates a complete baseline after ledger pruning");
    assert_eq!(
        new_target.disposition,
        IncrementalBackupCreateDisposition::BaselineAndAppended
    );
    assert_eq!(
        new_target
            .baseline_backup
            .as_ref()
            .expect("new target baseline")
            .manifest
            .tables
            .iter()
            .find(|table| table.table_name == "formal_memory_records")
            .expect("formal memory baseline table")
            .logical_row_count,
        1
    );
    finalize_incremental_backup_run(
        &store,
        &queue,
        &new_target_run,
        &new_target_fence,
        now + 170,
    );

    store
        .upsert_settings(UpsertFormalSettingsRequest {
            workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(),
            enabled: false,
            timezone_name: "UTC".to_owned(),
            binding_profile_id: XINGSHI_FORMAL_BINDING_PROFILE_ID.to_owned(),
            expected_revision: Some(1),
            now_unix_ms: now + 180,
        })
        .expect("write a change after the replacement target baseline");
    let replacement_cursor = new_target.manifest.last_change_seq;
    let full_snapshot_run =
        claim_incremental_backup_run(&store, "full-snapshot", "2027-01", now + 190);
    let full_snapshot_fence = claim_incremental_backup_step(
        &store,
        &queue,
        &full_snapshot_run,
        "full-snapshot-worker",
        now + 200,
        4,
    );
    new_target_backup
        .create_backup_fenced(
            BackupRequest {
                backup_id: "xbackup_incremental_backup_audit_full_snapshot".to_owned(),
                run_id: full_snapshot_run.run_id.clone(),
                workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(),
                period_key: full_snapshot_run.period_key.clone(),
                created_at_unix_ms: full_snapshot_run.created_at_unix_ms,
            },
            &full_snapshot_fence,
            full_snapshot_run.created_at_unix_ms,
        )
        .expect("standalone full snapshot while an incremental chain is active");
    finalize_incremental_backup_run(
        &store,
        &queue,
        &full_snapshot_run,
        &full_snapshot_fence,
        now + 210,
    );
    assert!(
        catalog
            .connect(&target)
            .expect("pending delta inspection client")
            .query_one(
                "SELECT EXISTS (
                     SELECT 1 FROM yichen_xingshi.backup_change_ledger
                     WHERE workspace_id = $1 AND change_seq > $2
                 )",
                &[
                    &INCREMENTAL_BACKUP_WORKSPACE,
                    &i64::try_from(replacement_cursor).expect("replacement cursor fits postgres"),
                ],
            )
            .expect("pending delta survives standalone full snapshot")
            .get::<_, bool>(0),
        "a standalone full snapshot must not prune a pending incremental delta"
    );

    let replacement_append_run =
        claim_incremental_backup_run(&store, "new-target-append", "2027-02", now + 220);
    let replacement_append_fence = claim_incremental_backup_step(
        &store,
        &queue,
        &replacement_append_run,
        "incremental-worker-new-target-append",
        now + 230,
        5,
    );
    let replacement_append = new_target_backup
        .create_incremental_backup_fenced(
            BackupRequest {
                backup_id: "xbackup_incremental_backup_audit_new_target_append".to_owned(),
                run_id: replacement_append_run.run_id.clone(),
                workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(),
                period_key: replacement_append_run.period_key.clone(),
                created_at_unix_ms: replacement_append_run.created_at_unix_ms,
            },
            &replacement_append_fence,
            replacement_append_run.created_at_unix_ms,
        )
        .expect("replacement target appends its first real delta");
    assert_eq!(
        replacement_append.disposition,
        IncrementalBackupCreateDisposition::Appended
    );
    assert!(replacement_append.manifest.change_count > 0);
    finalize_incremental_backup_run(
        &store,
        &queue,
        &replacement_append_run,
        &replacement_append_fence,
        now + 240,
    );
    let replacement_baseline = new_target
        .baseline_backup
        .as_ref()
        .expect("replacement target baseline receipt");
    let replacement_chain = super::load_incremental_backup_chain(
        &new_target_root,
        &replacement_baseline.manifest,
        &replacement_baseline.manifest_sha256,
    )
    .expect("replacement baseline and incremental chain verify together");
    assert_eq!(
        replacement_chain
            .last()
            .expect("replacement incremental chain")
            .manifest
            .segment_id,
        replacement_append.segment_id
    );

    let anchor_table = replacement_baseline
        .manifest
        .tables
        .iter()
        .find(|table| table.byte_count > 0)
        .expect("replacement baseline contains a nonempty table");
    let anchor_table_path =
        PathBuf::from(&replacement_baseline.directory).join(&anchor_table.file_name);
    let anchor_table_bytes = std::fs::read(&anchor_table_path).expect("read baseline tail fixture");
    let mut damaged_tail = anchor_table_bytes.clone();
    *damaged_tail
        .last_mut()
        .expect("nonempty anchor table has a final byte") ^= 1;
    std::fs::write(&anchor_table_path, &damaged_tail).expect("damage baseline final page");

    let tail_run = claim_incremental_backup_run(&store, "tail-check", "2027-03", now + 245);
    let tail_fence = claim_incremental_backup_step(
        &store,
        &queue,
        &tail_run,
        "incremental-worker-tail-check",
        now + 246,
        6,
    );
    let tail_request = BackupRequest {
        backup_id: "xbackup_incremental_backup_audit_tail_check".to_owned(),
        run_id: tail_run.run_id.clone(),
        workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(),
        period_key: tail_run.period_key.clone(),
        created_at_unix_ms: tail_run.created_at_unix_ms,
    };
    let mut inspect = catalog
        .connect(&target)
        .expect("tail rejection inspection client");
    let state_before = inspect
        .query_one(
            "SELECT cursor.last_change_seq,
                    (SELECT count(*) FROM yichen_xingshi.backup_change_ledger
                     WHERE workspace_id = $1) AS ledger_count
             FROM yichen_xingshi.incremental_backup_cursors AS cursor
             WHERE cursor.workspace_id = $1",
            &[&INCREMENTAL_BACKUP_WORKSPACE],
        )
        .expect("read state before rejected tail check");
    let state_before = (
        state_before.get::<_, i64>("last_change_seq"),
        state_before.get::<_, i64>("ledger_count"),
    );
    let error = new_target_backup
        .create_incremental_backup_fenced(
            tail_request.clone(),
            &tail_fence,
            tail_run.created_at_unix_ms,
        )
        .expect_err("damaged baseline tail must reject incremental append");
    assert_eq!(
        error.diagnostic_code(),
        "xingshi.formal_backup_integrity_anchor_invalid"
    );
    let state_after = inspect
        .query_one(
            "SELECT cursor.last_change_seq,
                    (SELECT count(*) FROM yichen_xingshi.backup_change_ledger
                     WHERE workspace_id = $1) AS ledger_count
             FROM yichen_xingshi.incremental_backup_cursors AS cursor
             WHERE cursor.workspace_id = $1",
            &[&INCREMENTAL_BACKUP_WORKSPACE],
        )
        .expect("read state after rejected tail check");
    assert_eq!(
        state_before,
        (
            state_after.get::<_, i64>("last_change_seq"),
            state_after.get::<_, i64>("ledger_count"),
        ),
        "a rejected bounded anchor check must not move cursor or prune ledger"
    );
    std::fs::write(&anchor_table_path, &anchor_table_bytes).expect("restore baseline final page");
    new_target_backup
        .create_incremental_backup_fenced(tail_request, &tail_fence, tail_run.created_at_unix_ms)
        .expect("restored baseline tail permits the same append");
    finalize_incremental_backup_run(&store, &queue, &tail_run, &tail_fence, now + 260);

    let unknown_run = claim_incremental_backup_run(&store, "unknown", "2027-04", now + 280);
    let unknown_fence = claim_incremental_backup_step(
        &store,
        &queue,
        &unknown_run,
        "incremental-worker-unknown",
        now + 290,
        7,
    );
    let unknown_changed_at = i64::try_from(now + 300).expect("unknown change timestamp");
    catalog
        .connect(&target)
        .expect("unknown-table inspection client")
        .execute(
            "INSERT INTO yichen_xingshi.backup_change_ledger
                (workspace_id, table_name, operation, row_key, row_json, changed_at_unix_ms)
             VALUES ($1, 'formal_memory_records_202613', 'insert', 'unknown-partition',
                     '{}'::jsonb, $2)",
            &[&INCREMENTAL_BACKUP_WORKSPACE, &unknown_changed_at],
        )
        .expect("seed malformed partition name ledger row");
    let error = new_target_backup
        .create_incremental_backup_fenced(
            BackupRequest {
                backup_id: "xbackup_incremental_backup_audit_unknown".to_owned(),
                run_id: unknown_run.run_id.clone(),
                workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(),
                period_key: unknown_run.period_key.clone(),
                created_at_unix_ms: unknown_run.created_at_unix_ms,
            },
            &unknown_fence,
            unknown_run.created_at_unix_ms,
        )
        .expect_err("non-month formal-memory names remain fail-closed");
    assert_eq!(
        error.diagnostic_code(),
        "xingshi.formal_backup_integrity_change_table_unknown"
    );

    drop(new_target_backup);
    drop(backup);
    drop(queue);
    drop(store);
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("stop cluster");
    std::fs::remove_dir_all(root).expect("remove temporary root");
}

std::thread_local! {
    static CURRENT_RESTORE_TEST_DIAGNOSTIC: std::cell::RefCell<Option<Value>> = const { std::cell::RefCell::new(None) };
}

struct CurrentRestoreTestDiagnosticGuard;

impl Drop for CurrentRestoreTestDiagnosticGuard {
    fn drop(&mut self) {
        CURRENT_RESTORE_TEST_DIAGNOSTIC.with(|state| *state.borrow_mut() = None);
    }
}

pub(super) fn set_current_restore_test_row(table: &str, key: &str) {
    CURRENT_RESTORE_TEST_DIAGNOSTIC.with(|state| {
        if let Some(state) = state.borrow_mut().as_mut() {
            state["table_name"] = json!(table.chars().take(128).collect::<String>());
            state["source_row_key"] = json!(key.chars().take(512).collect::<String>());
        }
    });
}

pub(super) fn record_current_restore_test_sql_error(error: &postgres::Error) {
    let Some(db) = error.as_db_error() else { return };
    CURRENT_RESTORE_TEST_DIAGNOSTIC.with(|state| {
        let mut state = state.borrow_mut();
        let Some(state) = state.as_mut() else { return };
        let item = json!({
            "stage":state["stage"],"table_name":state["table_name"],"source_row_key":state["source_row_key"],
            "sqlstate":db.code().code(),"constraint":db.constraint().map(|value| value.chars().take(128).collect::<String>()),
        });
        let errors = state["sql_errors"].as_array_mut().expect("test diagnostic array");
        if errors.len() < 8 {
            errors.push(item);
        } else {
            state["sql_errors_truncated"] = Value::Bool(true);
        }
    });
}

fn current_restore_observed(
    service: &XingshiJsonlBackupService,
    request: crate::XingshiOfflineRestoreRequest,
    target_store: &PostgresXingshiFormalStore,
) -> crate::XingshiRestoreReceipt {
    CURRENT_RESTORE_TEST_DIAGNOSTIC.with(|state| {
        assert!(state.borrow_mut().replace(json!({
            "stage":null,"table_name":null,"source_row_key":null,"sql_errors":[],"sql_errors_truncated":false,
        })).is_none(), "no nested restore diagnostic");
    });
    let _guard = CurrentRestoreTestDiagnosticGuard;
    let result = service.restore_backup_offline_observed(request, &mut |event| {
        CURRENT_RESTORE_TEST_DIAGNOSTIC.with(|state| {
            if let Some(state) = state.borrow_mut().as_mut() {
                state["stage"] = json!(event.stage);
                if event.table_name.is_some() {
                    state["table_name"] = json!(event.table_name);
                }
            }
        });
    });
    let failed = match &result {
        Err(_) => true,
        Ok(receipt) => !matches!(receipt.disposition,
            crate::XingshiRestoreDisposition::Restored | crate::XingshiRestoreDisposition::Existing),
    };
    if failed {
        CURRENT_RESTORE_TEST_DIAGNOSTIC.with(|state| println!("CURRENT_RESTORE_FAILURE_SQL {}", state.borrow().as_ref().expect("active test diagnostic")));
        if let Ok(receipt) = &result {
            println!("CURRENT_RESTORE_FAILURE_COUNTS {}", json!({"row_error_counts":receipt.restored_row_error_counts}));
            let page = target_store.query_business_page(&crate::RuntimeBusinessQueryRequest {
                workspace_id: receipt.workspace_id.clone(), dataset: "restore_row_errors".to_owned(),
                query_text: None, organization_id: None, activity_scope: None,
                limit: 5, offset: 0, max_output_bytes: 40_960,
            }).expect("bounded actual failure projection");
            let rows = page["records"].as_array().expect("failure records").iter().map(|row| json!({
                "table_name":row["table_name"],"target_key":row["target_key"],"source_row_key":row["source_row_key"],
                "source_kind":row["source_kind"],"source_id":row["source_id"],"operation":row["operation"],"error_code":row["error_code"],
            })).collect::<Vec<_>>();
            println!("CURRENT_RESTORE_FAILURE_METADATA {}", json!({"total":page["total"],"has_more":page["has_more"],"records":rows}));
        }
    }
    result.expect("current normal offline restore, never a fallback")
}

#[test]
fn current_restore_dependency_order_preserves_verified_inventory() {
    let specs = super::current_backup_specs().expect("current inventory");
    let tables = specs.iter().enumerate().map(|(index, spec)| super::XingshiBackupTableManifest {
        table_name: spec.table_name.to_owned(), file_name: spec.file_name.to_owned(),
        logical_row_count: index as u64, physical_entry_count: index as u64,
        byte_count: index as u64, sha256: "a".repeat(64), first_key: None, last_key: None,
    }).collect::<Vec<_>>();
    let original_tables = tables.clone();
    let original_specs = specs.iter().map(|spec| spec.table_name).collect::<Vec<_>>();
    assert_eq!(original_specs, super::XINGSHI_FORMAL_BACKUP_TABLES);
    let ordered = super::baseline_restore_application_order(&specs, &tables).expect("explicit application order");
    let names = ordered.iter().map(|(spec, _)| spec.table_name).collect::<Vec<_>>();
    let position = |name| names.iter().position(|candidate| *candidate == name).expect("dependency table");
    assert!(position("formal_memory_identity_registry") < position("formal_memory_records"));
    for dependent in ["formal_memory_identity_aliases", "formal_memory_source_receipts", "formal_memory_organizer_inputs"] {
        assert!(position("formal_memory_identity_registry") < position(dependent));
    }
    assert!(position("formal_memory_organizer_inputs") < position("formal_memory_revisions"));
    assert_eq!(names.iter().copied().collect::<BTreeSet<_>>(), original_specs.iter().copied().collect());
    for (spec, table) in &ordered {
        assert_eq!(spec.table_name, table.table_name);
        assert_eq!(spec.file_name, table.file_name);
        let inventory_index = original_specs.iter().position(|name| *name == spec.table_name).expect("original pairing");
        assert_eq!(table.logical_row_count, inventory_index as u64);
    }
    let clear = super::replacement_restore_clear_order(&ordered).expect("reverse actual clear dependencies");
    let clear_position = |name| clear.iter().position(|spec| spec.table_name == name).expect("clear table");
    assert!(clear_position("formal_memory_revisions") < clear_position("formal_memory_organizer_inputs"));
    for dependent in ["formal_memory_records", "formal_memory_identity_aliases", "formal_memory_source_receipts", "formal_memory_organizer_inputs"] {
        assert!(clear_position(dependent) < clear_position("formal_memory_identity_registry"));
    }
    assert!(clear_position("formal_memory_records") < clear_position("formal_memory_history_heads"));
    assert_eq!(clear.iter().map(|spec| spec.table_name).collect::<BTreeSet<_>>(), original_specs.iter().copied().collect());
    assert_eq!(tables, original_tables, "application planning never edits signed table metadata");
    assert_eq!(super::current_backup_specs().expect("unchanged export inventory").iter().map(|spec| spec.table_name).collect::<Vec<_>>(), original_specs);
    let mut wrong_order = tables.clone();
    wrong_order.swap(0, 1);
    assert!(super::baseline_restore_application_order(&specs, &wrong_order).is_err());
    let mut wrong_file = tables.clone();
    wrong_file[0].file_name = "other.jsonl".to_owned();
    assert!(super::baseline_restore_application_order(&specs, &wrong_file).is_err());
    assert!(super::baseline_restore_application_order(&specs, &tables[..tables.len() - 1]).is_err());
}

fn current_restore_memory_snapshot(
    client: &mut impl postgres::GenericClient,
    memory_id: &str,
) -> (Value, crate::organizer::FormalMemoryOrganizerInput) {
    let record: Value = client.query_one(
        "SELECT to_jsonb(memory) || jsonb_build_object('payload_storage','inline','payload_manifest_json',NULL)
         FROM yichen_xingshi.formal_memory_records_logical AS memory
         WHERE workspace_id=$1 AND canonical_memory_id=$2",
        &[&INCREMENTAL_BACKUP_WORKSPACE, &memory_id],
    ).expect("whole current logical memory snapshot").get(0);
    let stored = client.query_one(
        "SELECT organizer_input_json,organizer_input_sha256 FROM yichen_xingshi.formal_memory_organizer_inputs_logical
         WHERE workspace_id=$1 AND canonical_memory_id=$2 ORDER BY input_revision DESC LIMIT 1",
        &[&INCREMENTAL_BACKUP_WORKSPACE, &memory_id],
    ).expect("whole current immutable input");
    let input = crate::organizer::organizer_input_from_storage(stored.get(0), record["final_standard_information_json"].clone())
        .expect("existing full current input hydration");
    assert_eq!(input.canonical_memory_id, memory_id);
    assert_eq!(input.input_sha256, stored.get::<_, String>(1));
    let mut canonical = serde_json::to_value(&input).expect("typed current input");
    canonical.as_object_mut().expect("typed input object").remove("input_sha256").expect("declared input witness");
    assert_eq!(crate::canonical::canonical_sha256(&canonical).expect("full current input witness"), input.input_sha256);
    (record, input)
}

fn current_restore_fixture_maintenance(
    store: &PostgresXingshiFormalStore,
    memory_id: &str,
    nonce: &str,
    revision_text: &str,
    now: u64,
) -> crate::FormalMemoryMaintenanceTarget {
    let current = store.formal_memory_maintenance_target(INCREMENTAL_BACKUP_WORKSPACE, memory_id)
        .expect("current maintenance owner target");
    let mut zones = current.zones;
    zones.body_parts[0]["text"] = json!(revision_text);
    let request = crate::FormalMemoryMaintenanceRequest {
        workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(), canonical_memory_id: memory_id.to_owned(),
        expected_revision: current.revision, action: crate::FormalMemoryMaintenanceAction::Update, zones: Some(zones),
        reason: "current restore dependency fixture".to_owned(), actor_person_id: format!("person_{}", &nonce[..32]),
        now_unix_ms: now,
    };
    let candidate_sha256 = crate::formal_memory_maintenance_candidate_sha256(&request).expect("actual maintenance candidate");
    store.maintain_formal_memory(&request, &crate::VerifiedFormalMemoryMaintenanceReauth {
        receipt_id: format!("current-restore-reauth-{now}"), actor_person_id: request.actor_person_id.clone(),
        proposal_id: format!("memmaint:{}", &candidate_sha256[..32]), candidate_sha256,
        purpose: crate::FORMAL_MEMORY_MAINTENANCE_REAUTH_PURPOSE.to_owned(), decision: "yes".to_owned(),
        credential_revision: 1, issued_at_unix_ms: now - 1, expires_at_unix_ms: now + 10_000,
        authentication_source: Default::default(),
    }).expect("existing privileged maintenance with synthetic verified test evidence").target
}

fn current_restore_record_replay_boundaries(client: &mut postgres::Client, record: &Value, now: u64) {
    let memory_id = record["canonical_memory_id"].as_str().expect("current boundary memory ID");
    for existing_head in [true, false] {
        let mut transaction = client.transaction().expect("rollback-only current replay boundary");
        if existing_head {
            transaction.execute("UPDATE yichen_xingshi.formal_memory_history_heads SET active_generation=7,
                maintenance_revision=19,pending_operation_id=$2,updated_at_unix_ms=1 WHERE workspace_id=$1",
                &[&INCREMENTAL_BACKUP_WORKSPACE, &"d".repeat(64)]).expect("complete valid historical head fixture");
        } else {
            transaction.execute("DELETE FROM yichen_xingshi.formal_memory_history_heads WHERE workspace_id=$1",
                &[&INCREMENTAL_BACKUP_WORKSPACE]).expect("absent head boundary fixture");
        }
        let head_before = transaction.query_opt("SELECT to_jsonb(head) FROM yichen_xingshi.formal_memory_history_heads AS head WHERE workspace_id=$1",
            &[&INCREMENTAL_BACKUP_WORKSPACE]).expect("whole head boundary").map(|row| row.get::<_, Value>(0));
        assert_eq!(head_before.is_some(), existing_head);
        let metadata = super::load_restore_table_metadata(&mut transaction, "formal_memory_records").expect("actual record metadata");
        super::apply_restore_row(&mut transaction, "formal_memory_records", &metadata, "update", record, true,
            super::XINGSHI_FORMAL_DATABASE_MIGRATION_VERSION)
            .expect("record replay keeps imported or absent head");
        let head_after = transaction.query_opt("SELECT to_jsonb(head) FROM yichen_xingshi.formal_memory_history_heads AS head WHERE workspace_id=$1",
            &[&INCREMENTAL_BACKUP_WORKSPACE]).expect("whole updated head").map(|row| row.get::<_, Value>(0));
        assert!(head_before == head_after, "record update replay changes imported generation/pending/revision/time or invents a head");
        for _ in 0..2 {
            super::apply_restore_row(&mut transaction, "formal_memory_records", &metadata, "delete", record, true,
                super::XINGSHI_FORMAL_DATABASE_MIGRATION_VERSION)
                .expect("legal current record delete and repeated absent delete");
            assert_eq!(transaction.query_one("SELECT count(*) FROM yichen_xingshi.formal_memory_records WHERE workspace_id=$1 AND canonical_memory_id=$2",
                &[&INCREMENTAL_BACKUP_WORKSPACE, &memory_id]).expect("deleted record projection").get::<_, i64>(0), 0);
            let head_after = transaction.query_opt("SELECT to_jsonb(head) FROM yichen_xingshi.formal_memory_history_heads AS head WHERE workspace_id=$1",
                &[&INCREMENTAL_BACKUP_WORKSPACE]).expect("whole deleted head").map(|row| row.get::<_, Value>(0));
            assert!(head_before == head_after, "record delete replay must preserve the complete prior head, including absence");
        }
        transaction.rollback().expect("boundary never changes retained source or restored data");
    }

    let mut transaction = client.transaction().expect("rollback-only rejected row proof");
    let metadata = super::load_restore_table_metadata(&mut transaction, "formal_memory_records").expect("guard metadata");
    let before = current_restore_memory_snapshot(&mut transaction, memory_id);
    let head_before: Value = transaction.query_one("SELECT to_jsonb(head) FROM yichen_xingshi.formal_memory_history_heads AS head WHERE workspace_id=$1",
        &[&INCREMENTAL_BACKUP_WORKSPACE]).expect("guard whole prior head").get(0);
    let ledger_before: i64 = transaction.query_one("SELECT count(*) FROM yichen_xingshi.backup_change_ledger WHERE workspace_id=$1
        AND table_name IN ('formal_memory_records','formal_memory_history_heads')",
        &[&INCREMENTAL_BACKUP_WORKSPACE]).expect("guard prior relevant ledger").get(0);
    let mut invalid = record.clone();
    invalid["revision"] = json!(0);
    CURRENT_RESTORE_TEST_DIAGNOSTIC.with(|state| assert!(state.borrow_mut().replace(json!({
        "stage":"incremental_record_guard","table_name":null,"source_row_key":null,"sql_errors":[],"sql_errors_truncated":false,
    })).is_none(), "no nested boundary diagnostic"));
    let _guard = CurrentRestoreTestDiagnosticGuard;
    assert!(!super::restore_one_row_with_error_projection(&mut transaction, "formal_memory_records", &metadata, memory_id,
        &invalid, INCREMENTAL_BACKUP_WORKSPACE, &BTreeSet::new(), super::RestoreSourceKind::Incremental,
        "current-rollback-only-guard", super::XINGSHI_FORMAL_DATABASE_MIGRATION_VERSION, "update", now, false)
        .expect("existing row rejection and quarantine"));
    CURRENT_RESTORE_TEST_DIAGNOSTIC.with(|state| {
        let state = state.borrow();
        let diagnostic = state.as_ref().expect("bounded SQL evidence");
        assert_eq!(diagnostic["sql_errors"][0]["sqlstate"].as_str(), Some("23514"));
        println!("CURRENT_RESTORE_EXPECTED_GUARD {diagnostic}");
    });
    assert!(current_restore_memory_snapshot(&mut transaction, memory_id) == before, "guard rejection changed whole record/input");
    let head_after: Value = transaction.query_one("SELECT to_jsonb(head) FROM yichen_xingshi.formal_memory_history_heads AS head WHERE workspace_id=$1",
        &[&INCREMENTAL_BACKUP_WORKSPACE]).expect("guard whole resulting head").get(0);
    assert!(head_before == head_after, "guard rejection changed complete maintenance head");
    assert_eq!(transaction.query_one("SELECT count(*) FROM yichen_xingshi.backup_change_ledger WHERE workspace_id=$1
        AND table_name IN ('formal_memory_records','formal_memory_history_heads')",
        &[&INCREMENTAL_BACKUP_WORKSPACE]).expect("guard relevant ledger unchanged").get::<_, i64>(0), ledger_before);
    assert_eq!(transaction.query_one("SELECT count(*) FROM yichen_xingshi.restore_row_errors WHERE workspace_id=$1",
        &[&INCREMENTAL_BACKUP_WORKSPACE]).expect("normal rejected row is quarantined").get::<_, i64>(0), 1);
    transaction.rollback().expect("discard only this rollback-only guard fixture");
    println!("CURRENT_RESTORE_REPLAY_BOUNDARIES {}", json!({"complete_existing_head":true,"absent_head":true,
        "record_delete_and_repeated_delete":true,"row_guard_record_head_ledger_rollback":true,"scope":"rollback-only restore primitive, not retention authorization"}));
}

#[test]
#[ignore = "root-serial only: current isolated PG baseline/replace dependencies and real update/delete incremental ledger"]
fn current_restore_require_empty_replace_and_incremental_update_delete() {
    let started = std::time::Instant::now();
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared runtime"));
    let now = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_millis() as u64;
    let nonce = super::sha256_bytes(format!("current-restore:{}:{now}", std::process::id()).as_bytes());
    let owner = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.validation/r7-20261013/repair-batch-a03/backup")
        .canonicalize().expect("exact current repair evidence owner");
    let root = owner.join(format!("current-restore-{}", &nonce[..32]));
    std::fs::create_dir(&root).expect("fresh owned current fixture");
    let root = root.canonicalize().expect("owned fixture canonical path");
    assert!(root.starts_with(&owner) && root != owner);
    println!("CURRENT_RESTORE_FIXTURE {}", root.display());
    let credential = BootstrapCredential::from_secret(super::sha256_bytes(format!("synthetic:{nonce}").as_bytes()))
        .expect("new synthetic bootstrap");
    PostgresClusterInitializer::new(&runtime, root.join("cluster")).expect("initializer").initialize(&credential)
        .expect("new current isolated cluster");
    let mut manager = PostgresProcessManager::new(&runtime, root.join("cluster"), credential).expect("manager");
    manager.start().expect("original strict listener and authentication gates");
    let catalog = manager.database_catalog().expect("normal catalog");
    let source_key = WorkspaceDatabaseKey::new(nonce[..32].to_owned()).expect("source key");
    let target_key = WorkspaceDatabaseKey::new(nonce[32..].to_owned()).expect("target key");
    let source_target = DatabaseTarget::workspace(&source_key);
    let target = DatabaseTarget::workspace(&target_key);
    for (key, database) in [(&source_key, &source_target), (&target_key, &target)] {
        catalog.ensure_workspace_database(key).expect("new owned database");
        catalog.apply_migrations(database, &job_migration_set().expect("job migrations")).expect("current jobs");
        catalog.apply_migrations(database, &xingshi_formal_migration_set().expect("formal migrations")).expect("current formal schema");
        catalog.apply_migrations(database, &beichen_governance_migration_set().expect("governance migrations")).expect("current governance schema");
    }
    let store = PostgresXingshiFormalStore::new(catalog.connect(&source_target).expect("source owner"));
    let queue = PostgresJobQueue::new(catalog.connect(&source_target).expect("source job owner"));
    let backup_root = root.join("backups");
    let backup = XingshiJsonlBackupService::new(catalog.connect(&source_target).expect("source backup owner"), &backup_root,
        "current-restore-repair").expect("actual current backup service");
    let restore = XingshiJsonlBackupService::new(catalog.connect(&target).expect("target restore owner"), &backup_root,
        "current-restore-repair").expect("actual current restore service");
    let target_store = PostgresXingshiFormalStore::new(catalog.connect(&target).expect("target formal owner"));
    let mut source = catalog.connect(&source_target).expect("owned source fixture inspection");
    let mut restored = catalog.connect(&target).expect("owned target inspection");
    store.upsert_settings(UpsertFormalSettingsRequest {
        workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(), enabled: true, timezone_name: "UTC".to_owned(),
        binding_profile_id: XINGSHI_FORMAL_BINDING_PROFILE_ID.to_owned(), expected_revision: None, now_unix_ms: now,
    }).expect("actual settings owner");
    let lease_id = format!("current-restore-lease-{}", &nonce[..16]);
    let holder_id = format!("current-restore-holder-{}", &nonce[..16]);
    store.acquire_organizer_write_lease(OrganizerWriteLeaseRequest {
        workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(), lease_id: lease_id.clone(), holder_id: holder_id.clone(),
        scope: OrganizerWriteScope::FormalMemory, lease_duration_ms: 30_000, now_unix_ms: now,
    }).expect("original organizer lease").expect("lease acquired");
    let (inline, inline_text) = super::memory_payload_audit_tests::maximum_native_source_entry(&nonce, 1, 4096);
    let (segmented, segmented_text) = super::memory_payload_audit_tests::maximum_native_source_entry(&nonce, 2, 300_000);
    let receipt = store.ingest_formal_memory_page(FormalMemoryM01PageRequest {
        workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(), write_lease_id: lease_id.clone(),
        source_cursor: 0, next_source_cursor: 2, source_high_watermark: 2, entries: vec![inline, segmented], ingested_at_unix_ms: now + 1,
    }).expect("real inline and segmented current source admission");
    assert_eq!(receipt.inserted_count, 2);
    let inline_id = receipt.canonical_memory_ids[0].clone();
    let segmented_id = receipt.canonical_memory_ids[1].clone();
    for (memory_id, storage) in [(&inline_id, "inline"), (&segmented_id, "segmented")] {
        assert_eq!(source.query_one("SELECT payload_storage FROM yichen_xingshi.formal_memory_records WHERE workspace_id=$1 AND canonical_memory_id=$2",
            &[&INCREMENTAL_BACKUP_WORKSPACE, &memory_id]).expect("actual physical representation").get::<_, String>(0), storage);
    }
    let inline_baseline = current_restore_memory_snapshot(&mut source, &inline_id);
    let segmented_baseline = current_restore_memory_snapshot(&mut source, &segmented_id);
    assert!(inline_baseline.0["content"].as_str() == Some(inline_text.as_str()));
    assert!(segmented_baseline.0["content"].as_str() == Some(segmented_text.as_str()));
    let mut missing_identity = restored.transaction().expect("missing identity rollback-only guard fixture");
    let error = match missing_identity.query_one(
        "SELECT yichen_xingshi.write_formal_memory_payload($1,$2,'record',1,'{}'::jsonb)",
        &[&INCREMENTAL_BACKUP_WORKSPACE, &segmented_id],
    ) {
        Err(error) => error,
        Ok(_) => panic!("segmented payload must not admit an absent current identity"),
    };
    assert_eq!(error.code().map(postgres::error::SqlState::code), Some("XX001"));
    println!("CURRENT_RESTORE_EXPECTED_GUARD {}", json!({"stage":"missing_identity","table_name":"formal_memory_records","memory_id":segmented_id,
        "sqlstate":error.code().map(postgres::error::SqlState::code),"constraint":error.as_db_error().and_then(|db| db.constraint())}));
    missing_identity.rollback().expect("absent identity guard leaves target empty");
    store.release_organizer_write_lease(crate::ReleaseOrganizerWriteLeaseRequest {
        workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(), lease_id, holder_id, released_at_unix_ms: now + 5,
    }).expect("release actual ingestion lease");

    let person_create = crate::BusinessMutationRequest {
        dataset: "relationship_records".to_owned(), action: "create".to_owned(),
        record_id: None, person_id: None, expected_revision: None, expected_modified_at_unix_ms: None,
        payload: Some(json!({
            "objective_identity_attributes":{"display_name":"fixture retired person"},
            "objective_relationships":[], "subjective_relationships":[], "subjective_affinity":0,
            "knowledge_and_experiences":[], "long_term_summary":"restore fixture", "occurred_week":"2026-W35"
        })),
        reason: "isolated lifecycle backup fixture".to_owned(), source_refs: vec![inline_id.clone()],
    };
    let person = store.mutate_business(INCREMENTAL_BACKUP_WORKSPACE, "restore-lifecycle-create", &person_create)
        .expect("ordinary person for the verified baseline");
    let person_id = person.person_id.as_deref().expect("issued fixture PID");
    let person_state = |client: &mut postgres::Client| {
        let row = client.query_one(
            "SELECT lifecycle_status, EXISTS(SELECT 1 FROM yichen_xingshi.relationship_records
                                            WHERE workspace_id=$1 AND person_id=$2)
             FROM yichen_xingshi.relationship_person_identity_registry
             WHERE workspace_id=$1 AND person_id=$2",
            &[&INCREMENTAL_BACKUP_WORKSPACE, &person_id],
        ).expect("authoritative lifecycle state");
        (row.get::<_, String>(0), row.get::<_, bool>(1))
    };

    let baseline_run = claim_incremental_backup_run(&store, "current-restore-baseline", "2026-08", now + 10);
    let baseline_fence = claim_incremental_backup_step(&store, &queue, &baseline_run, "current-restore-baseline-worker", now + 20, 601);
    let baseline_request = BackupRequest { backup_id: format!("xbackup_current_restore_{}", &nonce[..32]), run_id: baseline_run.run_id.clone(),
        workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(), period_key: baseline_run.period_key.clone(), created_at_unix_ms: baseline_run.created_at_unix_ms };
    let initial = backup.create_incremental_backup_fenced(baseline_request.clone(), &baseline_fence, baseline_run.created_at_unix_ms)
        .expect("actual current baseline service");
    let baseline = initial.baseline_backup.as_ref().expect("baseline receipt");
    assert_eq!(initial.manifest.change_count, 0);
    assert_eq!(baseline.manifest.tables.iter().map(|table| table.table_name.as_str()).collect::<Vec<_>>(), super::XINGSHI_FORMAL_BACKUP_TABLES);
    finalize_incremental_backup_run(&store, &queue, &baseline_run, &baseline_fence, now + 40);
    let request = |suffix: &str, mode| crate::XingshiOfflineRestoreRequest {
        restore_id: format!("current-restore-{suffix}-{}", &nonce[..16]), backup: baseline_request.clone(),
        expected_manifest_sha256: baseline.manifest_sha256.clone(), offline_fence_id: format!("current-owned-no-workers-{}", &nonce[..16]),
        mode, restored_at_unix_ms: now + 60,
    };
    let empty_request = request("empty", crate::XingshiRestoreMode::RequireEmpty);
    assert_eq!(current_restore_observed(&restore, empty_request.clone(), &target_store).disposition, crate::XingshiRestoreDisposition::Restored);
    assert_eq!(person_state(&mut restored), ("active".to_owned(), true));
    assert!(current_restore_memory_snapshot(&mut restored, &inline_id) == inline_baseline, "whole inline baseline mismatch");
    assert!(current_restore_memory_snapshot(&mut restored, &segmented_id) == segmented_baseline, "whole segmented baseline mismatch");
    assert_eq!(restore.restore_backup_offline(empty_request).expect("original clean receipt replay").disposition, crate::XingshiRestoreDisposition::Existing);
    let replace_request = request("replace", crate::XingshiRestoreMode::ReplaceWorkspace);
    assert_eq!(current_restore_observed(&restore, replace_request, &target_store).disposition, crate::XingshiRestoreDisposition::Restored);
    assert!(current_restore_memory_snapshot(&mut restored, &inline_id) == inline_baseline, "whole inline replacement mismatch");
    assert!(current_restore_memory_snapshot(&mut restored, &segmented_id) == segmented_baseline, "whole segmented replacement mismatch");
    assert_eq!(restored.query_one("SELECT count(*) FROM yichen_xingshi.formal_memory_history_heads WHERE workspace_id=$1",
        &[&INCREMENTAL_BACKUP_WORKSPACE]).expect("replacement clears derived record-delete fence").get::<_, i64>(0), 0);
    assert_eq!(restored.query_one("SELECT count(*) FROM yichen_xingshi.restore_row_errors WHERE workspace_id=$1",
        &[&INCREMENTAL_BACKUP_WORKSPACE]).expect("clean replacement error projection").get::<_, i64>(0), 0);

    let first_revision = current_restore_fixture_maintenance(&store, &segmented_id, &nonce, &format!("first:{segmented_text}"), now + 100);
    let first_run = claim_incremental_backup_run(&store, "current-restore-update-one", "2026-09", now + 120);
    let first_fence = claim_incremental_backup_step(&store, &queue, &first_run, "current-restore-update-one-worker", now + 130, 602);
    let first = backup.create_incremental_backup_fenced(BackupRequest { backup_id: format!("xbackup_current_update_one_{}", &nonce[..32]),
        run_id: first_run.run_id.clone(), workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(), period_key: first_run.period_key.clone(),
        created_at_unix_ms: first_run.created_at_unix_ms }, &first_fence, first_run.created_at_unix_ms).expect("first real update segment");
    assert!(first.manifest.change_count > 0);
    assert_eq!(first.manifest.previous_segment_id.as_deref(), Some(initial.segment_id.as_str()));
    finalize_incremental_backup_run(&store, &queue, &first_run, &first_fence, now + 150);
    current_restore_fixture_maintenance(&store, &segmented_id, &nonce, &format!("second:{segmented_text}"), now + 170);
    let final_revision = current_restore_fixture_maintenance(&store, &segmented_id, &nonce, &format!("final:{segmented_text}"), now + 180);
    let old_revision = i64::try_from(first_revision.revision).expect("historical revision token");
    let unreferenced: bool = source.query_one(
        "SELECT NOT EXISTS (SELECT 1 FROM yichen_xingshi.formal_memory_records WHERE workspace_id=$1 AND canonical_memory_id=$2 AND revision=$3)
         AND NOT EXISTS (SELECT 1 FROM yichen_xingshi.formal_run_input_manifest_members WHERE canonical_memory_id=$2 AND memory_revision=$3)",
        &[&INCREMENTAL_BACKUP_WORKSPACE, &segmented_id, &old_revision],
    ).expect("fixture-only historical/current reference preconditions").get(0);
    assert!(unreferenced, "delete fixture cannot remove current or foreign referenced input");
    let mut wrong_delete = source.transaction().expect("wrong-order rollback-only FK proof");
    let error = match wrong_delete.execute("DELETE FROM yichen_xingshi.formal_memory_organizer_inputs WHERE workspace_id=$1 AND canonical_memory_id=$2 AND input_revision=$3",
        &[&INCREMENTAL_BACKUP_WORKSPACE, &segmented_id, &old_revision]) {
        Err(error) => error,
        Ok(_) => panic!("input cannot be deleted before its revision dependency"),
    };
    assert_eq!(error.code().map(postgres::error::SqlState::code), Some("23503"));
    println!("CURRENT_RESTORE_EXPECTED_GUARD {}", json!({"stage":"revision_before_input_delete","table_name":"formal_memory_organizer_inputs","memory_id":segmented_id,
        "sqlstate":error.code().map(postgres::error::SqlState::code),"constraint":error.as_db_error().and_then(|db| db.constraint())}));
    wrong_delete.rollback().expect("retain exact history after wrong-order rejection");
    // Authorized disposable database fixture only: mirror the source owner's
    // legal FK order, not its consume/retention-policy admission protocol.
    let mut delete = source.transaction().expect("legal current database delete fixture");
    assert_eq!(delete.execute("DELETE FROM yichen_xingshi.formal_memory_revisions WHERE workspace_id=$1 AND canonical_memory_id=$2 AND revision=$3",
        &[&INCREMENTAL_BACKUP_WORKSPACE, &segmented_id, &old_revision]).expect("delete historical revision first"), 1);
    assert_eq!(delete.execute("DELETE FROM yichen_xingshi.formal_memory_organizer_inputs WHERE workspace_id=$1 AND canonical_memory_id=$2 AND input_revision=$3",
        &[&INCREMENTAL_BACKUP_WORKSPACE, &segmented_id, &old_revision]).expect("delete unreferenced historical input second"), 1);
    delete.commit().expect("normal source triggers persist delete ledger and payload cleanup");
    let ledger = source.query("SELECT change_seq,table_name,operation FROM yichen_xingshi.backup_change_ledger
        WHERE workspace_id=$1 AND table_name IN ('formal_memory_records','formal_memory_organizer_inputs','formal_memory_revisions') ORDER BY change_seq",
        &[&INCREMENTAL_BACKUP_WORKSPACE]).expect("actual ordered source ledger metadata");
    let revision_delete = ledger.iter().position(|row| row.get::<_, String>(1) == "formal_memory_revisions" && row.get::<_, String>(2) == "delete").expect("revision delete ledger");
    let input_delete = ledger.iter().position(|row| row.get::<_, String>(1) == "formal_memory_organizer_inputs" && row.get::<_, String>(2) == "delete").expect("input delete ledger");
    assert!(revision_delete < input_delete, "real source change_seq keeps delete dependency");
    assert_eq!(ledger.iter().filter(|row| row.get::<_, String>(1) == "formal_memory_records").count(), 1, "same-key pending record updates coalesce, not a full SQL transaction log");
    let final_snapshot = current_restore_memory_snapshot(&mut source, &segmented_id);
    let source_head: Value = source.query_one("SELECT to_jsonb(head) FROM yichen_xingshi.formal_memory_history_heads AS head WHERE workspace_id=$1",
        &[&INCREMENTAL_BACKUP_WORKSPACE]).expect("current source history fence").get(0);
    let person_delete = crate::BusinessMutationRequest {
        action: "delete".to_owned(), person_id: person.person_id.clone(),
        expected_revision: person.revision, payload: None, ..person_create
    };
    let deletion = store.mutate_business(INCREMENTAL_BACKUP_WORKSPACE, "restore-lifecycle-delete", &person_delete)
        .expect("real deletion writes the source tombstone and receipt");
    assert_eq!(deletion.disposition, "deleted");
    assert_eq!(person_state(&mut source), ("tombstoned".to_owned(), false));
    let final_run = claim_incremental_backup_run(&store, "current-restore-final", "2026-10", now + 200);
    let final_fence = claim_incremental_backup_step(&store, &queue, &final_run, "current-restore-final-worker", now + 210, 603);
    let final_segment = backup.create_incremental_backup_fenced(BackupRequest { backup_id: format!("xbackup_current_final_{}", &nonce[..32]),
        run_id: final_run.run_id.clone(), workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(), period_key: final_run.period_key.clone(),
        created_at_unix_ms: final_run.created_at_unix_ms }, &final_fence, final_run.created_at_unix_ms).expect("second real update/delete segment");
    assert!(final_segment.manifest.change_count > 0);
    assert_eq!(final_segment.manifest.previous_segment_id.as_deref(), Some(first.segment_id.as_str()));
    finalize_incremental_backup_run(&store, &queue, &final_run, &final_fence, now + 230);
    let final_request = request("final", crate::XingshiRestoreMode::ReplaceWorkspace);
    assert_eq!(current_restore_observed(&restore, final_request.clone(), &target_store).disposition, crate::XingshiRestoreDisposition::Restored);
    assert_eq!(person_state(&mut restored), ("tombstoned".to_owned(), false));
    assert_eq!(target_store.get_business_mutation_receipt(INCREMENTAL_BACKUP_WORKSPACE, "restore-lifecycle-delete").unwrap(), Some(deletion));
    assert!(current_restore_memory_snapshot(&mut restored, &inline_id) == inline_baseline, "unchanged inline source survives incremental restore");
    assert!(current_restore_memory_snapshot(&mut restored, &segmented_id) == final_snapshot, "whole current record/input differs after update/delete restore");
    assert!(target_store.formal_memory_maintenance_target(INCREMENTAL_BACKUP_WORKSPACE, &segmented_id).expect("restored complete target") == final_revision,
        "whole current maintenance target mismatch");
    for table in ["formal_memory_revisions", "formal_memory_organizer_inputs"] {
        let field = if table == "formal_memory_revisions" { "revision" } else { "input_revision" };
        assert_eq!(restored.query_one(&format!("SELECT count(*) FROM yichen_xingshi.{table} WHERE workspace_id=$1 AND canonical_memory_id=$2 AND {field}=$3"),
            &[&INCREMENTAL_BACKUP_WORKSPACE, &segmented_id, &old_revision]).expect("deleted history stays absent across segments").get::<_, i64>(0), 0);
    }
    let target_head: Value = restored.query_one("SELECT to_jsonb(head) FROM yichen_xingshi.formal_memory_history_heads AS head WHERE workspace_id=$1",
        &[&INCREMENTAL_BACKUP_WORKSPACE]).expect("restored history fence").get(0);
    println!("CURRENT_RESTORE_INCREMENT_FENCE {}", json!({"source":source_head,"target":target_head}));
    assert!(source_head == target_head, "restored current history fence differs; do not hide trigger/ledger sequencing");
    assert_eq!(restore.restore_backup_offline(final_request).expect("final original restore receipt replay").disposition, crate::XingshiRestoreDisposition::Existing);
    let older = restore.restore_backup_offline(request("old-baseline-conflict", crate::XingshiRestoreMode::ReplaceWorkspace))
        .expect_err("a new attempt cannot restore a pre-retirement baseline over a tombstone");
    assert_eq!(older.diagnostic_code(), super::relationship_lifecycle::PERSON_LIFECYCLE_CONFLICT);
    assert_eq!(person_state(&mut restored), ("tombstoned".to_owned(), false));
    assert!(current_restore_memory_snapshot(&mut restored, &segmented_id) == final_snapshot, "conflict rolled back the entire replacement");
    let exact_old_row = super::XingshiRowRestoreRequest {
        restore_attempt_id: "retired-person-exact-row".to_owned(), backup: baseline_request.clone(),
        table_name: "relationship_records".to_owned(), target_key: json!({
            "workspace_id": INCREMENTAL_BACKUP_WORKSPACE, "record_id":person.record_id
        }), expected_current: super::XingshiRowRestoreExpectedCurrent::Absent, restored_at_unix_ms: now + 241,
    };
    let row_error = restore.restore_backup_row(exact_old_row.clone()).expect_err("exact old row cannot revive a retired PID");
    assert_eq!(row_error.diagnostic_code(), super::relationship_lifecycle::PERSON_LIFECYCLE_CONFLICT);
    assert_eq!(restore.row_restore_status(&exact_old_row).unwrap(), None, "conflict must not create a partial row or receipt");
    assert_eq!(person_state(&mut restored), ("tombstoned".to_owned(), false));

    let complete_run = claim_incremental_backup_run(&store, "current-restore-with-tombstone", "2026-11", now + 250);
    let complete_fence = claim_incremental_backup_step(&store, &queue, &complete_run, "current-restore-with-tombstone-worker", now + 260, 604);
    let complete_request = BackupRequest {
        backup_id: format!("xbackup_current_tombstone_{}", &nonce[..32]), run_id: complete_run.run_id.clone(),
        workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(), period_key: complete_run.period_key.clone(),
        created_at_unix_ms: complete_run.created_at_unix_ms,
    };
    let complete = backup.create_backup_fenced(complete_request.clone(), &complete_fence, complete_run.created_at_unix_ms)
        .expect("new full snapshot preserves the retired registry row");
    finalize_incremental_backup_run(&store, &queue, &complete_run, &complete_fence, now + 270);
    let complete_restore = crate::XingshiOfflineRestoreRequest {
        backup: complete_request, expected_manifest_sha256: complete.manifest_sha256, restored_at_unix_ms: now + 280,
        ..request("post-delete-complete", crate::XingshiRestoreMode::ReplaceWorkspace)
    };
    assert!(target_store.sync_beichen_self_identity(INCREMENTAL_BACKUP_WORKSPACE, "Target assistant", now + 275).unwrap());
    let self_lookup = crate::RuntimeIdentityResolveRequest {
        workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(), ingress_domain: "system_internal".to_owned(),
        stable_endpoint: "module:beichen".to_owned(), channel_account_id: "beichen:self".to_owned(),
    };
    let before_self = target_store.resolve_runtime_identity(&self_lookup).unwrap().unwrap();
    let forbidden_self_row = super::XingshiRowRestoreRequest {
        restore_attempt_id: "self-exact-row-blocked".to_owned(), backup: complete_restore.backup.clone(),
        table_name: "relationship_records".to_owned(), target_key: json!({
            "workspace_id": INCREMENTAL_BACKUP_WORKSPACE, "record_id":crate::BEICHEN_SELF_PERSON_ID
        }), expected_current: super::XingshiRowRestoreExpectedCurrent::Absent, restored_at_unix_ms: now + 276,
    };
    let self_error = restore.restore_backup_row(forbidden_self_row.clone())
        .expect_err("single-row restore cannot target the managed self identity");
    assert_eq!(self_error.kind(), XingshiFormalErrorKind::InvalidTransition);
    assert_eq!(restore.row_restore_status(&forbidden_self_row).unwrap(), None);
    assert_eq!(current_restore_observed(&restore, complete_restore, &target_store).disposition, crate::XingshiRestoreDisposition::Restored);
    assert_eq!(target_store.resolve_runtime_identity(&self_lookup).unwrap(), Some(before_self));
    assert_eq!(person_state(&mut restored), ("tombstoned".to_owned(), false));
    assert_eq!(target_store.formal_memory_m01_watermark(INCREMENTAL_BACKUP_WORKSPACE).expect("final source watermark"), 2);
    assert_eq!(super::postgres_schema_fingerprint_sha256(&mut restored).expect("target schema/index"), baseline.manifest.postgres_schema_fingerprint_sha256);
    current_restore_record_replay_boundaries(&mut restored, &inline_baseline.0, now + 240);
    assert!(store.sync_beichen_self_identity(INCREMENTAL_BACKUP_WORKSPACE, "Source assistant", now + 290).unwrap());
    let self_run = claim_incremental_backup_run(&store, "current-restore-with-self", "2026-12", now + 300);
    let self_fence = claim_incremental_backup_step(&store, &queue, &self_run, "current-restore-with-self-worker", now + 310, 605);
    let self_request = BackupRequest {
        backup_id: format!("xbackup_current_self_{}", &nonce[..32]), run_id: self_run.run_id.clone(),
        workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(), period_key: self_run.period_key.clone(),
        created_at_unix_ms: self_run.created_at_unix_ms,
    };
    let with_self = backup.create_backup_fenced(self_request.clone(), &self_fence, self_run.created_at_unix_ms).unwrap();
    finalize_incremental_backup_run(&store, &queue, &self_run, &self_fence, now + 330);
    let restore_self = crate::XingshiOfflineRestoreRequest {
        backup: self_request, expected_manifest_sha256: with_self.manifest_sha256, restored_at_unix_ms: now + 340,
        ..request("complete-with-self", crate::XingshiRestoreMode::ReplaceWorkspace)
    };
    assert_eq!(current_restore_observed(&restore, restore_self, &target_store).disposition, crate::XingshiRestoreDisposition::Restored);
    let self_profile = target_store.resolve_runtime_identity(&self_lookup).unwrap().unwrap().person_profile.unwrap();
    assert_eq!(self_profile.objective_identity_attributes["display_name"], "Source assistant");
    assert_eq!(restored.query_one(
        "SELECT created_at_unix_ms FROM yichen_xingshi.relationship_person_identity_registry
         WHERE workspace_id=$1 AND person_id=$2", &[&INCREMENTAL_BACKUP_WORKSPACE, &crate::BEICHEN_SELF_PERSON_ID]
    ).unwrap().get::<_, i64>(0), (now + 275) as i64);
    drop(restored);
    drop(source);
    drop(target_store);
    drop(restore);
    drop(backup);
    drop(queue);
    drop(store);
    drop(catalog);
    manager.stop(StopReason::ApplicationShutdown).expect("normal focused owned shutdown");
    println!("CURRENT_RESTORE_RECEIPT {}", json!({"scope":"current source/target PG owners, not App authorization or retention policy",
        "fixture_retained":true,"elapsed_seconds":started.elapsed().as_secs_f64(),"owned_fixture_disk_bytes":maximum_owned_directory_bytes(&root),
        "source_canonical_sizes":[4096,300000],"incremental_segments_after_baseline":2,"external_model_requests":0}));
}

fn maximum_owned_directory_bytes(path: &std::path::Path) -> u64 {
    let mut total = 0;
    for entry in std::fs::read_dir(path).expect("owned fixture directory") {
        let entry = entry.expect("owned fixture entry");
        let metadata = std::fs::symlink_metadata(entry.path()).expect("owned fixture metadata");
        assert!(!metadata.file_type().is_symlink(), "no fixture link traversal");
        if metadata.is_dir() {
            total += maximum_owned_directory_bytes(&entry.path());
        } else if metadata.is_file() {
            total += metadata.len();
        }
    }
    total
}

fn assert_maximum_native_readback(
    client: &mut postgres::Client,
    store: &PostgresXingshiFormalStore,
    memory_id: &str,
    expected_text: &str,
    information_id: &str,
    final_hash: &str,
) -> crate::organizer::FormalMemoryOrganizerInput {
    let row = client.query_one(
        "SELECT content,body_parts_json,final_standard_information_json,revision
         FROM yichen_xingshi.formal_memory_records_logical
         WHERE workspace_id=$1 AND canonical_memory_id=$2",
        &[&INCREMENTAL_BACKUP_WORKSPACE, &memory_id],
    ).expect("complete logical maximum native row");
    assert!(row.get::<_, String>(0) == expected_text, "complete maximum content mismatch");
    let body_parts = row.try_get::<_, Option<Value>>(1).unwrap_or_else(|error| {
        panic!("maximum body_parts_json decode failed; SQL type {:?}; cause {error:?}", row.columns()[1].type_());
    }).expect("maximum logical body_parts_json is SQL NULL; no complete readback");
    assert!(body_parts[0]["text"].as_str() == Some(expected_text), "complete maximum body text mismatch");
    let final_information = row.try_get::<_, Option<Value>>(2).unwrap_or_else(|error| {
        panic!("maximum final_standard_information_json decode failed; SQL type {:?}; cause {error:?}", row.columns()[2].type_());
    }).expect("maximum logical final_standard_information_json is SQL NULL; no complete readback");
    assert!(final_information["content"][0]["text"].as_str() == Some(expected_text), "complete maximum final text mismatch");
    let record_revision = u64::try_from(row.get::<_, i64>(3)).expect("positive current record revision");
    let input_row = client.query_one(
        "SELECT organizer_input_json,input_revision,organizer_input_sha256
         FROM yichen_xingshi.formal_memory_organizer_inputs_logical
         WHERE workspace_id=$1 AND canonical_memory_id=$2 ORDER BY input_revision DESC LIMIT 1",
        &[&INCREMENTAL_BACKUP_WORKSPACE, &memory_id],
    ).expect("complete immutable logical organizer input");
    let stored_input = input_row.try_get::<_, Value>(0).expect("typed immutable stored input");
    let input = crate::organizer::organizer_input_from_storage(stored_input, final_information)
        .expect("production full organizer input hydration");
    let input_revision = u64::try_from(input_row.get::<_, i64>(1)).expect("positive immutable input revision");
    let input_sha256: String = input_row.get(2);
    assert_eq!(input.canonical_memory_id, memory_id);
    assert_eq!(input.zones.canonical_memory_id, memory_id);
    assert_eq!(input.information_id, information_id);
    assert_eq!(input.final_hash, final_hash);
    assert_eq!(input.input_revision, input_revision);
    assert_eq!(input.input_revision, record_revision);
    assert!(input.zones.body_parts[0]["text"].as_str() == Some(expected_text), "complete immutable zones text mismatch");
    assert!(input.final_standard_information["content"][0]["text"].as_str() == Some(expected_text), "complete hydrated final text mismatch");
    assert_eq!(input.input_sha256, input_sha256);
    let mut canonical_input = serde_json::to_value(&input).expect("complete typed input value");
    let declared_sha256 = canonical_input.as_object_mut().expect("typed input object")
        .remove("input_sha256").expect("declared input hash field");
    assert_eq!(declared_sha256.as_str(), Some(input_sha256.as_str()));
    assert_eq!(crate::canonical::canonical_sha256(&canonical_input).expect("production canonical full input hash"), input_sha256);
    let receipt = store.formal_memory_recovery_readback(INCREMENTAL_BACKUP_WORKSPACE, information_id, final_hash)
        .expect("actual current parent/input/origin closure").expect("exact source recovery receipt");
    assert_eq!(receipt.canonical_memory_id, input.canonical_memory_id);
    assert_eq!(receipt.information_id, input.information_id);
    assert_eq!(receipt.final_hash, input.final_hash);
    assert_eq!(receipt.journal_content_hash, input.journal_content_hash);
    assert_eq!(receipt.origin_m01_seq, input.origin_m01_seq);
    assert_eq!(receipt.formal_revision, input.input_revision);
    assert!(receipt.highest_contiguous_origin_m01_seq >= input.origin_m01_seq);
    let tail = expected_text.rsplit_once("R7_MAXIMUM_NATIVE_TAIL_").expect("tail locator").1;
    let found = store.query_business(&crate::RuntimeBusinessQueryRequest {
        workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(), dataset: "formal_memory".to_owned(),
        query_text: Some(format!("R7_MAXIMUM_NATIVE_TAIL_{tail}")), organization_id: None,
        activity_scope: None, limit: 10, offset: 0, max_output_bytes: 40_960,
    }).expect("business keyword reads maximum tail, not physical preview");
    assert_eq!(found["records"].as_array().expect("records").len(), 1);
    assert_eq!(found["records"][0]["record_id"], memory_id);
    input
}

#[test]
#[ignore = "root-serial only: prepared PostgreSQL runtime, two maximum synthetic sources and actual backup/restore services"]
fn maximum_payload_actual_backup_service_restore_and_restart() {
    let started = std::time::Instant::now();
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared runtime"));
    let now = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_millis() as u64;
    let nonce = super::sha256_bytes(format!("r7-maximum:{}:{now}", std::process::id()).as_bytes());
    let owner = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.validation/r7-20261013/maximum-storage")
        .canonicalize().expect("existing exact maximum owner directory");
    let root = owner.join(format!("native-max-{}", &nonce[..32]));
    std::fs::create_dir(&root).expect("fresh nonce fixture, never reuse live data");
    let root = root.canonicalize().expect("canonical owned nonce");
    assert!(root.starts_with(&owner) && root != owner);
    println!("R7_MAXIMUM_NATIVE_FIXTURE {}", root.display());
    let credential = BootstrapCredential::from_secret(super::sha256_bytes(format!("synthetic:{nonce}").as_bytes()))
        .expect("synthetic credential");
    PostgresClusterInitializer::new(&runtime, root.join("cluster")).expect("initializer")
        .initialize(&credential).expect("new isolated cluster");
    let mut manager = PostgresProcessManager::new(&runtime, root.join("cluster"), credential).expect("manager");
    manager.start().expect("original strict owned loopback listener gate; no bypass");
    let catalog = manager.database_catalog().expect("catalog");
    let source_key = WorkspaceDatabaseKey::new(nonce[..32].to_owned()).expect("source nonce database key");
    let target_key = WorkspaceDatabaseKey::new(nonce[32..].to_owned()).expect("target nonce database key");
    let source_target = DatabaseTarget::workspace(&source_key);
    let restore_target = DatabaseTarget::workspace(&target_key);
    for (key, target) in [(&source_key, &source_target), (&target_key, &restore_target)] {
        catalog.ensure_workspace_database(key).expect("owned database");
        catalog.apply_migrations(target, &job_migration_set().expect("job migrations")).expect("jobs schema");
        catalog.apply_migrations(target, &xingshi_formal_migration_set().expect("formal migrations")).expect("current formal schema");
        catalog.apply_migrations(target, &beichen_governance_migration_set().expect("governance migrations")).expect("current governance schema");
    }
    let store = PostgresXingshiFormalStore::new(catalog.connect(&source_target).expect("source owner"));
    let queue = PostgresJobQueue::new(catalog.connect(&source_target).expect("queue owner"));
    let backup_root = root.join("backups");
    let backup = XingshiJsonlBackupService::new(catalog.connect(&source_target).expect("backup owner"), &backup_root,
        "r7-maximum-no-model").expect("actual backup service");
    store.upsert_settings(UpsertFormalSettingsRequest {
        workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(), enabled: true, timezone_name: "UTC".to_owned(),
        binding_profile_id: XINGSHI_FORMAL_BINDING_PROFILE_ID.to_owned(), expected_revision: None, now_unix_ms: now,
    }).expect("settings owner");
    let lease_id = format!("maximum-lease-{}", &nonce[..16]);
    let holder_id = format!("maximum-holder-{}", &nonce[..16]);
    store.acquire_organizer_write_lease(OrganizerWriteLeaseRequest {
        workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(), lease_id: lease_id.clone(), holder_id: holder_id.clone(),
        scope: OrganizerWriteScope::FormalMemory, lease_duration_ms: 30_000, now_unix_ms: now,
    }).expect("original organizer write lease");
    let page = |cursor: u64, entry: FormalMemoryM01PageEntry| FormalMemoryM01PageRequest {
        workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(), write_lease_id: lease_id.clone(), source_cursor: cursor,
        next_source_cursor: cursor + 1, source_high_watermark: cursor + 1, entries: vec![entry], ingested_at_unix_ms: now + 1,
    };
    let (near, near_text) = super::memory_payload_audit_tests::maximum_native_source_entry(&nonce, 1, crate::MAX_FORMAL_MEMORY_LOGICAL_BYTES - 1);
    let near_information = near.information_id.clone();
    let near_hash = near.final_hash.clone();
    let near_receipt = store.ingest_formal_memory_page(page(0, near)).expect("near-16MiB native source admission");
    assert_eq!(near_receipt.inserted_count, 1);
    assert_eq!(near_receipt.highest_contiguous_origin_m01_seq, 1);
    let near_id = near_receipt.canonical_memory_ids[0].clone();
    let (exact, exact_text) = super::memory_payload_audit_tests::maximum_native_source_entry(&nonce, 2, crate::MAX_FORMAL_MEMORY_LOGICAL_BYTES);
    let exact_information = exact.information_id.clone();
    let exact_hash = exact.final_hash.clone();
    let mut inspect = catalog.connect(&source_target).expect("owned source inspection");
    let ledger_before: i64 = inspect.query_one("SELECT count(*) FROM yichen_xingshi.backup_change_ledger WHERE workspace_id=$1",
        &[&INCREMENTAL_BACKUP_WORKSPACE]).expect("pre-failure ledger count").get(0);
    inspect.batch_execute("CREATE FUNCTION yichen_xingshi.r7_maximum_owned_part_failure() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN IF NEW.payload_kind='record' AND NEW.segment_index=8 THEN RAISE EXCEPTION 'r7 synthetic maximum middle part interruption'; END IF; RETURN NEW; END $$;
        CREATE TRIGGER r7_maximum_owned_part_failure BEFORE INSERT ON yichen_xingshi.formal_memory_payload_segments
        FOR EACH ROW EXECUTE FUNCTION yichen_xingshi.r7_maximum_owned_part_failure();").expect("owned fixture-only fault, not production schema change");
    assert!(store.ingest_formal_memory_page(page(1, exact.clone())).is_err());
    assert_eq!(store.formal_memory_m01_watermark(INCREMENTAL_BACKUP_WORKSPACE).expect("failed ingest watermark"), 1);
    assert_eq!(inspect.query_one("SELECT count(*) FROM yichen_xingshi.backup_change_ledger WHERE workspace_id=$1",
        &[&INCREMENTAL_BACKUP_WORKSPACE]).expect("failed ingest ledger").get::<_, i64>(0), ledger_before);
    inspect.batch_execute("DROP TRIGGER r7_maximum_owned_part_failure ON yichen_xingshi.formal_memory_payload_segments;
        DROP FUNCTION yichen_xingshi.r7_maximum_owned_part_failure();").expect("remove only injected owned fault before fingerprint/export");
    let baseline_run = claim_incremental_backup_run(&store, "maximum-baseline", "2026-08", now + 10);
    let baseline_fence = claim_incremental_backup_step(&store, &queue, &baseline_run, "maximum-baseline-worker", now + 20, 501);
    let baseline_request = BackupRequest { backup_id: format!("xbackup_maximum_{}", &nonce[..32]), run_id: baseline_run.run_id.clone(),
        workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(), period_key: baseline_run.period_key.clone(), created_at_unix_ms: baseline_run.created_at_unix_ms };
    let baseline_delta = backup.create_incremental_backup_fenced(baseline_request.clone(), &baseline_fence, baseline_run.created_at_unix_ms)
        .expect("actual full baseline export and initial delta");
    assert_eq!(baseline_delta.disposition, IncrementalBackupCreateDisposition::BaselineAndAppended);
    let baseline = baseline_delta.baseline_backup.as_ref().expect("actual full baseline receipt").clone();
    assert!(!baseline.manifest.includes_host_artifacts, "Notebook is a separately verified SQLite owner, not falsely included here");
    let memory_table = baseline.manifest.tables.iter().find(|table| table.table_name == "formal_memory_records").expect("memory table manifest");
    assert_eq!(memory_table.logical_row_count, 1);
    assert!(memory_table.physical_entry_count > memory_table.logical_row_count);
    assert!(memory_table.first_key.is_some() && memory_table.last_key.is_some() && memory_table.sha256.len() == 64);
    finalize_incremental_backup_run(&store, &queue, &baseline_run, &baseline_fence, now + 40);
    let exact_receipt = store.ingest_formal_memory_page(page(1, exact.clone())).expect("same failed source commits after rollback");
    assert_eq!(exact_receipt.inserted_count, 1);
    assert_eq!(exact_receipt.highest_contiguous_origin_m01_seq, 2);
    let exact_id = exact_receipt.canonical_memory_ids[0].clone();
    let duplicate = store.ingest_formal_memory_page(page(1, exact)).expect("same source replay proves full closure");
    assert_eq!(duplicate.inserted_count, 0);
    assert_eq!(duplicate.duplicate_count, 1);
    assert_eq!(duplicate.canonical_memory_ids, exact_receipt.canonical_memory_ids);
    let (too_large, _) = super::memory_payload_audit_tests::maximum_native_source_entry(&nonce, 3, crate::MAX_FORMAL_MEMORY_LOGICAL_BYTES + 1);
    assert!(store.ingest_formal_memory_page(page(2, too_large)).is_err());
    assert_eq!(store.formal_memory_m01_watermark(INCREMENTAL_BACKUP_WORKSPACE).expect("over-limit watermark"), 2);
    let source_near_input = assert_maximum_native_readback(&mut inspect, &store, &near_id, &near_text, &near_information, &near_hash);
    let source_exact_input = assert_maximum_native_readback(&mut inspect, &store, &exact_id, &exact_text, &exact_information, &exact_hash);
    let mut largest_physical_bytes = 0;
    for table in ["formal_memory_records", "formal_memory_organizer_inputs", "backup_change_ledger", "formal_memory_payload_segments"] {
        let largest: i32 = inspect.query_one(&format!("SELECT coalesce(max(octet_length(row_to_json(row)::text)),0) FROM yichen_xingshi.{table} AS row WHERE workspace_id=$1"),
            &[&INCREMENTAL_BACKUP_WORKSPACE]).expect("physical row observation").get(0);
        assert!(largest as usize <= crate::MAX_FORMAL_MEMORY_PHYSICAL_ROW_BYTES, "{table}: {largest}");
        largest_physical_bytes = largest_physical_bytes.max(largest);
    }
    store.release_organizer_write_lease(crate::ReleaseOrganizerWriteLeaseRequest {
        workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(), lease_id, holder_id,
        released_at_unix_ms: now + 90,
    }).expect("release actual owned write lease");
    let append_run = claim_incremental_backup_run(&store, "maximum-append", "2026-09", now + 100);
    let append_fence = claim_incremental_backup_step(&store, &queue, &append_run, "maximum-append-worker", now + 110, 502);
    let append = backup.create_incremental_backup_fenced(BackupRequest { backup_id: format!("xbackup_maximum_delta_{}", &nonce[..32]),
        run_id: append_run.run_id.clone(), workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(), period_key: append_run.period_key.clone(),
        created_at_unix_ms: append_run.created_at_unix_ms }, &append_fence, append_run.created_at_unix_ms).expect("actual non-empty incremental export");
    assert_eq!(append.disposition, IncrementalBackupCreateDisposition::Appended);
    assert!(append.manifest.change_count > 0);
    let layout = append.manifest.changes_layout.as_ref().expect("schema-2 chunked incremental layout");
    assert!(layout.physical_entry_count > layout.logical_row_count);
    assert_eq!(append.manifest.previous_segment_id.as_deref(), Some(baseline_delta.segment_id.as_str()));
    finalize_incremental_backup_run(&store, &queue, &append_run, &append_fence, now + 130);
    let source_schema = baseline.manifest.postgres_schema_fingerprint_sha256.clone();
    drop(inspect);
    drop(backup);
    drop(queue);
    drop(store);
    drop(catalog);
    manager.stop(StopReason::ApplicationShutdown).expect("controlled full owned cluster stop before restore");
    manager.start().expect("normal owned cluster restart preserves original listener gate");
    let catalog = manager.database_catalog().expect("restarted catalog");
    let restore = XingshiJsonlBackupService::new(catalog.connect(&restore_target).expect("empty target restore owner"), &backup_root,
        "r7-maximum-no-model").expect("restore service over original actual files");
    let restore_request = crate::XingshiOfflineRestoreRequest { restore_id: format!("maximum-restore-{}", &nonce[..32]),
        backup: baseline_request, expected_manifest_sha256: baseline.manifest_sha256.clone(), offline_fence_id: format!("owned-no-workers-{}", &nonce[..16]),
        mode: crate::XingshiRestoreMode::RequireEmpty, restored_at_unix_ms: now + 200 };
    let restore_diagnostic_store = PostgresXingshiFormalStore::new(catalog.connect(&restore_target).expect("bounded restore diagnostic owner"));
    let restored = current_restore_observed(&restore, restore_request.clone(), &restore_diagnostic_store);
    drop(restore_diagnostic_store);
    assert_eq!(restored.disposition, crate::XingshiRestoreDisposition::Restored);
    assert!(restored.restored_row_error_counts.values().all(|count| *count == 0));
    assert_eq!(restore.restore_backup_offline(restore_request).expect("same durable restore receipt").disposition, crate::XingshiRestoreDisposition::Existing);
    let target_store = PostgresXingshiFormalStore::new(catalog.connect(&restore_target).expect("restored target owner"));
    let mut target_inspect = catalog.connect(&restore_target).expect("target inspection");
    assert_eq!(target_store.formal_memory_m01_watermark(INCREMENTAL_BACKUP_WORKSPACE).expect("restored contiguous origin watermark"), 2);
    let restored_near_input = assert_maximum_native_readback(&mut target_inspect, &target_store, &near_id, &near_text, &near_information, &near_hash);
    assert!(restored_near_input == source_near_input, "complete restored near input mismatch");
    let restored_exact_input = assert_maximum_native_readback(&mut target_inspect, &target_store, &exact_id, &exact_text, &exact_information, &exact_hash);
    assert!(restored_exact_input == source_exact_input, "complete restored exact input mismatch");
    drop(restored_near_input);
    drop(restored_exact_input);
    assert_eq!(super::postgres_schema_fingerprint_sha256(&mut target_inspect).expect("restored actual tables/checks/index fingerprint"), source_schema);
    drop(target_inspect);
    drop(target_store);
    drop(restore);
    drop(catalog);
    manager.stop(StopReason::ApplicationShutdown).expect("stop after restore");
    manager.start().expect("normal target availability restart");
    let catalog = manager.database_catalog().expect("second restarted catalog");
    let target_store = PostgresXingshiFormalStore::new(catalog.connect(&restore_target).expect("cold-reopened target owner"));
    let mut target_inspect = catalog.connect(&restore_target).expect("cold-reopened target inspection");
    assert_eq!(target_store.formal_memory_m01_watermark(INCREMENTAL_BACKUP_WORKSPACE).expect("cold-reopened watermark"), 2);
    let reopened_exact_input = assert_maximum_native_readback(&mut target_inspect, &target_store, &exact_id, &exact_text, &exact_information, &exact_hash);
    assert!(reopened_exact_input == source_exact_input, "complete cold-reopened exact input mismatch");
    drop(target_inspect);
    drop(target_store);
    drop(catalog);
    manager.stop(StopReason::ApplicationShutdown).expect("final normal owned shutdown");
    let disk_bytes = maximum_owned_directory_bytes(&root);
    let metrics = json!({"schema_version":1,"scope":"actual native PostgreSQL owners and backup service; not packaged App or Notebook orchestration",
        "canonical_source_sizes":[crate::MAX_FORMAL_MEMORY_LOGICAL_BYTES - 1,crate::MAX_FORMAL_MEMORY_LOGICAL_BYTES],
        "maximum_physical_row_bytes":largest_physical_bytes,"incremental_change_count":append.manifest.change_count,
        "incremental_physical_entries":layout.physical_entry_count,"owned_fixture_disk_bytes":disk_bytes,
        "elapsed_seconds":started.elapsed().as_secs_f64(),"native_peak_ram_observation":"root process-tree monitor, when available",
        "external_model_requests":0,"fixture_retained_for_root":true});
    std::fs::write(root.join("receipt.json"), serde_json::to_vec_pretty(&metrics).expect("metrics encoding")).expect("owned metadata-only receipt");
    println!("R7_MAXIMUM_NATIVE_RECEIPT {}", metrics);
}

#[test]
#[ignore = "root-serial only: read bounded metadata from the exact retained maximum a04 fixture; never replay restore"]
fn maximum_a04_restore_row_error_metadata_readonly() {
    const FIXTURE_PREFIX: &str = "15de2aeb32902d38698a69531c6bf81e";
    const TARGET_KEY: &str = "9b11f6d3a5782e264f66ad5689e75c6c";
    const METADATA_FIELDS: &[&str] = &[
        "table_name", "target_key_sha256", "target_key", "source_row_key",
        "source_kind", "source_id", "operation", "error_code",
    ];
    let owner = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.validation/r7-20261013/maximum-storage")
        .canonicalize().expect("original maximum evidence owner");
    let expected_fixture = owner.join(format!("native-max-{FIXTURE_PREFIX}"));
    let fixture = expected_fixture.canonicalize().expect("exact retained a04 fixture");
    assert!(fixture == expected_fixture, "fixture must not redirect to another owner");
    let expected_cluster = fixture.join("cluster");
    let cluster = expected_cluster.canonicalize().expect("existing a04 cluster");
    assert!(cluster == expected_cluster, "cluster must remain inside the exact fixture");

    let receipt_path = owner.join("native-gate-a04/receipt.json");
    assert!(std::fs::metadata(&receipt_path).expect("original gate receipt metadata").len() <= 8192);
    let receipt: Value = serde_json::from_slice(&std::fs::read(receipt_path).expect("original gate receipt"))
        .expect("original gate receipt shape");
    assert_eq!(receipt["natural_exit_code"].as_i64(), Some(101));
    assert!(receipt["arguments"].as_array().expect("original selector arguments").iter().any(|argument| {
        argument.as_str() == Some("backup::backup_audit_tests::maximum_payload_actual_backup_service_restore_and_restart")
    }), "only the original maximum a04 failure is admitted");

    let identity_path = fixture.join(format!(
        "backups/xbackup_maximum_{FIXTURE_PREFIX}/formal_memory_identity_registry.jsonl"
    ));
    assert!(std::fs::metadata(&identity_path).expect("original identity metadata").len() <= 4096);
    let identity: Value = serde_json::from_slice(&std::fs::read(identity_path).expect("original synthetic identity"))
        .expect("original identity entry shape");
    assert_eq!(identity["entry_kind"].as_str(), Some("row"));
    assert_eq!(identity["row"]["workspace_id"].as_str(), Some(INCREMENTAL_BACKUP_WORKSPACE));
    assert_eq!(identity["row"]["identity_kind"].as_str(), Some("current"));
    assert_eq!(identity["row"]["canonical_memory_id"].as_str(), Some("20260827-000000000+0000-0000000001"));
    assert!(identity["row"]["physical_memory_id"] == identity["row"]["canonical_memory_id"]);
    let nonce = identity["row"]["origin_m01_information_id"].as_str()
        .and_then(|id| id.strip_prefix("synthetic-"))
        .and_then(|id| id.strip_suffix("-1"))
        .expect("complete original synthetic nonce, not a guessed credential");
    assert!(nonce.len() == 64 && nonce.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')));
    assert!(&nonce[..32] == FIXTURE_PREFIX && &nonce[32..] == TARGET_KEY, "original source/target binding mismatch");
    // This one SHA reconstructs the original synthetic credential, not a payload witness.
    let credential = BootstrapCredential::from_secret(super::sha256_bytes(format!("synthetic:{nonce}").as_bytes()))
        .expect("same original synthetic bootstrap identity");
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("original prepared runtime"));
    let mut manager = PostgresProcessManager::new(runtime, cluster, credential).expect("original cluster manager");
    manager.start().expect("normal existing-cluster startup and unchanged listener/authentication gates");
    let catalog = manager.database_catalog().expect("normal owner catalog");
    let key = WorkspaceDatabaseKey::new(TARGET_KEY.to_owned()).expect("exact original target key");
    let target = DatabaseTarget::workspace(&key);
    let mut client = catalog.connect(&target).expect("authenticate to the existing exact target; no provision");
    client.batch_execute("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .expect("one consistent SQL read-only diagnostic transaction");
    let binding = client.query_one(
        "SELECT current_database(), current_setting('transaction_read_only'), current_setting('transaction_isolation')",
        &[],
    ).expect("normal target and read-only transaction binding");
    assert_eq!(binding.get::<_, String>(0), target.database_name());
    assert_eq!(binding.get::<_, String>(1), "on");
    assert_eq!(binding.get::<_, String>(2), "repeatable read");
    let store = PostgresXingshiFormalStore::new(client);
    let mut expected_total = None;
    let mut observed_rows = 0_u64;
    let mut offset = 0_u64;
    let mut has_more = false;
    let mut pages_read = 0_u32;
    let mut counts = std::collections::BTreeMap::<(String, String, String), u64>::new();
    for page_index in 0..4_u32 {
        let page = store.query_business_page(&crate::RuntimeBusinessQueryRequest {
            workspace_id: INCREMENTAL_BACKUP_WORKSPACE.to_owned(), dataset: "restore_row_errors".to_owned(),
            query_text: None, organization_id: None, activity_scope: None,
            limit: 5, offset, max_output_bytes: 40_960,
        }).expect("existing native restore-error page; no fallback or expanded budget");
        let total = page["total"].as_u64().expect("exact owner row-error count");
        assert!(total > 0, "the retained a04 target must expose its actual row-error projection");
        if let Some(expected) = expected_total {
            assert_eq!(total, expected, "consistent read-only inventory count");
        } else {
            expected_total = Some(total);
        }
        let rows = page["records"].as_array().expect("typed error records");
        assert!(rows.len() <= 5);
        assert_eq!(page["page_complete"].as_bool(), Some(true));
        assert!(page["output_bytes"].as_u64().expect("owner page byte observation") <= 40_960);
        let mut metadata_rows = Vec::with_capacity(rows.len());
        for row in rows {
            let object = row.as_object().expect("typed error record object");
            let mut metadata = serde_json::Map::new();
            for field in METADATA_FIELDS {
                metadata.insert((*field).to_owned(), object.get(*field).expect("existing native metadata field").clone());
            }
            let group = (
                row["table_name"].as_str().expect("error table").to_owned(),
                row["source_kind"].as_str().expect("error source kind").to_owned(),
                row["error_code"].as_str().expect("actual stored error code").to_owned(),
            );
            *counts.entry(group).or_default() += 1;
            metadata_rows.push(Value::Object(metadata));
        }
        observed_rows += rows.len() as u64;
        has_more = page["has_more"].as_bool().expect("exact owner has-more flag");
        assert_eq!(page["truncated"].as_bool(), Some(has_more));
        println!("REPAIR_R8_A04_RESTORE_ERROR_PAGE {}", json!({
            "page":page_index + 1,"offset":offset,"count":rows.len(),"total":total,
            "has_more":has_more,"truncated":page["truncated"],"next_offset":page["next_offset"],
            "records":metadata_rows,
        }));
        pages_read += 1;
        if !has_more {
            assert_eq!(observed_rows, total, "complete metadata inventory covers exact count");
            break;
        }
        let next_offset = page["next_offset"].as_u64().expect("bounded next page offset");
        assert_eq!(next_offset, offset + rows.len() as u64);
        assert!(next_offset > offset && next_offset % 5 == 0);
        offset = next_offset;
    }
    store.client_for_read().expect("same normal read-only client").batch_execute("ROLLBACK")
        .expect("close diagnostic read-only transaction without writes");
    drop(store);
    drop(catalog);
    manager.stop(StopReason::ApplicationShutdown).expect("normal shutdown of only the exact owned fixture");
    let grouped_counts = counts.into_iter().map(|((table_name, source_kind, error_code), count)| {
        json!({"table_name":table_name,"source_kind":source_kind,"error_code":error_code,"observed_count":count})
    }).collect::<Vec<_>>();
    println!("REPAIR_R8_A04_RESTORE_ERROR_SUMMARY {}", json!({
        "schema_version":1,"scope":"retained a04 metadata only; no restore replay or repair",
        "fixture":fixture,"target_database":target.database_name(),"pages_read":pages_read,
        "observed_rows":observed_rows,"total":expected_total.expect("at least one original owner page"),
        "has_more":has_more,"truncated":has_more,"full_inventory":!has_more,
        "observed_counts":grouped_counts,"normal_owned_shutdown":true,
        "external_model_requests":0,"payload_hash_recalculations":0,
    }));
}

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME; creates an isolated PostgreSQL cluster"]
fn m01_audit_only_origins_preserve_continuity_and_restore_validation() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock should be after the Unix epoch")
        .as_millis() as u64;
    let root = std::env::temp_dir().join(format!("yichen-m01-audit-{}-{now}", std::process::id()));
    std::fs::create_dir_all(&root).expect("temporary test root should be created");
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
    let key = WorkspaceDatabaseKey::new("9".repeat(32))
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
    let store = PostgresXingshiFormalStore::new(
        catalog
            .connect(&target)
            .expect("test workspace database connection should succeed"),
    );
    let mut inspect = catalog
        .connect(&target)
        .expect("test workspace database connection should succeed");
    store
        .upsert_settings(UpsertFormalSettingsRequest {
            workspace_id: WORKSPACE.to_owned(),
            enabled: true,
            timezone_name: "UTC".to_owned(),
            binding_profile_id: XINGSHI_FORMAL_BINDING_PROFILE_ID.to_owned(),
            expected_revision: None,
            now_unix_ms: now,
        })
        .expect("test formal-memory settings should persist");
    store
        .acquire_organizer_write_lease(OrganizerWriteLeaseRequest {
            workspace_id: WORKSPACE.to_owned(),
            lease_id: "audit-ingest".to_owned(),
            holder_id: "audit-test".to_owned(),
            scope: OrganizerWriteScope::FormalMemory,
            lease_duration_ms: 60_000,
            now_unix_ms: now,
        })
        .expect("formal-memory test write lease should be acquired")
        .expect("optional test result should be present");
    let mut root_entry = entry(1);
    internal(&mut root_entry);
    root_entry.inline_snapshot["extensions"] = json!([marker()]);
    root_entry.inline_snapshot["category"] = json!("automation_wakeup");
    root_entry.inline_snapshot["content"][0]["text"] = json!("x".repeat(70_114));
    root_entry.inline_snapshot["source_proof"] = json!({"adapter": "xingshi_formal", "connector_id": "xingshi_graph", "protocol": "xingshi_formal", "normalization_version": "legacy-inbound-event-v1", "external_message_id": format!("xsf:{JOB}:analysis-l01-0001:a1:{}", "c".repeat(64))});
    let lifecycle = child(
        2,
        "system_notification",
        "internal",
        [
            "beichen.runtime",
            "beichen.runtime.lifecycle",
            "runtime-lifecycle-v1",
            "runtime-lifecycle-v1",
        ],
    );
    let mut response = child(
        3,
        "beichen_expression",
        "outbound",
        [
            "xingshi_formal",
            "xingshi_formal",
            "xingshi_formal",
            "legacy-hub-response-v1",
        ],
    );
    response.inline_snapshot["sent_at"] = json!("2026-08-30T08:00:00+08:00");
    response.inline_snapshot["extensions"] = json!([marker()]);
    let thought = child(
        4,
        "beichen_thought",
        "internal",
        [
            "beichen.model_output_adapter",
            "beichen.llm_gateway",
            "provider-reasoning-output-v1",
            "beichen-thought-v1",
        ],
    );
    let delivery = child(
        5,
        "system_notification",
        "internal",
        [
            "beichen.runtime.outbox",
            "beichen.response_delivery",
            "response-outbox-v1",
            "delivery-result-v1",
        ],
    );
    let mut qq = entry(6);
    qq.inline_snapshot["extensions"] = json!([marker(), {"namespace": "beichen.connector", "type_name": "inbound_handling", "version": "1", "visibility": "model_eligible", "value": {"main_prompt_eligible": false, "annotations": []}}]);
    let mut wrong_scope = lifecycle.clone();
    wrong_scope.origin_m01_seq = 7;
    wrong_scope.information_id = "audit-information-7".to_owned();
    wrong_scope.inline_snapshot["information_id"] = json!(wrong_scope.information_id);
    wrong_scope.inline_snapshot["path"]["activity_scope"] =
        json!(format!("activity:xjob_{}", "d".repeat(32)));
    let mut wrong_parent = child(
        8,
        "system_notification",
        "internal",
        [
            "beichen.runtime",
            "beichen.runtime.lifecycle",
            "runtime-lifecycle-v1",
            "runtime-lifecycle-v1",
        ],
    );
    wrong_parent.inline_snapshot["relations"][0]["reference_revision"] = json!("f".repeat(64));
    let ordinary = entry(9);
    let request = FormalMemoryM01PageRequest {
        workspace_id: WORKSPACE.to_owned(),
        write_lease_id: "audit-ingest".to_owned(),
        source_cursor: 0,
        next_source_cursor: 9,
        source_high_watermark: 9,
        entries: vec![
            root_entry,
            lifecycle,
            response,
            thought,
            delivery,
            qq,
            wrong_scope,
            wrong_parent,
            ordinary,
        ],
        ingested_at_unix_ms: now,
    };
    let result = store
        .ingest_formal_memory_page(request.clone())
        .expect("valid formal-memory test page should ingest");
    assert_eq!(
        (result.inserted_count, result.formal_memory_inserted_count),
        (9, 4)
    );
    assert_eq!(result.canonical_memory_ids.len(), 4);
    assert_eq!(result.highest_contiguous_origin_m01_seq, 9);
    let duplicate = store
        .ingest_formal_memory_page(request.clone())
        .expect("valid formal-memory test page should ingest");
    assert_eq!(
        (duplicate.inserted_count, duplicate.duplicate_count),
        (0, 9)
    );
    assert_eq!(duplicate.canonical_memory_ids, result.canonical_memory_ids);
    let audit = inspect.query_one("SELECT count(*) FROM yichen_xingshi.formal_memory_m01_origins WHERE destination_kind='audit_only' AND memory_id IS NULL AND destination_id=information_id AND audit_job_id=$1", &[&JOB]).expect("test database query should return a row").get::<_, i64>(0);
    assert_eq!(audit, 5);
    for table in [
        "formal_memory_records",
        "formal_memory_identity_registry",
        "formal_memory_organizer_inputs",
        "formal_memory_source_receipts",
    ] {
        assert_eq!(
            inspect
                .query_one(&format!("SELECT count(*) FROM yichen_xingshi.{table}"), &[])
                .expect("test database query should return a row")
                .get::<_, i64>(0),
            4,
            "{table}"
        );
    }
    assert_eq!(inspect.query_one("SELECT highest_contiguous_organizer_input_seq FROM yichen_xingshi.formal_memory_organizer_commit_heads WHERE workspace_id=$1", &[&WORKSPACE]).expect("test database query should return a row").get::<_, i64>(0), 4);
    assert!(
        store
            .formal_memory_recovery_readback(
                WORKSPACE,
                "audit-information-1",
                &format!("{:064x}", 1)
            )
            .expect("formal-memory recovery read-back should complete")
            .is_none()
    );
    assert!(
        store
            .formal_memory_recovery_readback(
                WORKSPACE,
                "audit-information-9",
                &format!("{:064x}", 9)
            )
            .expect("formal-memory recovery read-back should complete")
            .is_some()
    );
    let mut changed_hash = request.clone();
    changed_hash.entries[0].journal_content_hash = "f".repeat(64);
    assert!(store.ingest_formal_memory_page(changed_hash).is_err());
    let mut wrong_workspace = request.clone();
    wrong_workspace.workspace_id = "other-workspace".to_owned();
    assert!(store.ingest_formal_memory_page(wrong_workspace).is_err());
    let mut marked_root = request.entries[0].clone();
    marked_root.origin_m01_seq = 10;
    marked_root.information_id = "audit-information-10".to_owned();
    marked_root.inline_snapshot["information_id"] = json!(marked_root.information_id);
    marked_root.inline_snapshot["extensions"] = json!([marker()]);
    let mut malformed = entry(11);
    malformed.inline_snapshot["content"][0]["text"] = json!("ordinary".repeat(10_000));
    let invalid_content = store
        .ingest_formal_memory_page(FormalMemoryM01PageRequest {
            entries: vec![marked_root.clone(), malformed],
            source_cursor: 9,
            next_source_cursor: 11,
            source_high_watermark: 11,
            ..request.clone()
        })
        .expect_err("oversized M01 content should be rejected");
    assert_eq!(
        invalid_content.diagnostic_code(),
        "xingshi.formal_memory_content_invalid"
    );
    assert_eq!(
        store
            .formal_memory_m01_watermark(WORKSPACE)
            .expect("M01 continuity watermark should be readable"),
        9
    );
    assert_eq!(inspect.query_one("SELECT count(*) FROM yichen_xingshi.formal_memory_m01_origins WHERE origin_m01_seq=10", &[]).expect("test database query should return a row").get::<_, i64>(0), 0);
    let marked = store
        .ingest_formal_memory_page(FormalMemoryM01PageRequest {
            entries: vec![marked_root],
            source_cursor: 9,
            next_source_cursor: 10,
            source_high_watermark: 10,
            ..request.clone()
        })
        .expect("valid formal-memory test page should ingest");
    assert_eq!(
        (marked.inserted_count, marked.formal_memory_inserted_count),
        (1, 0)
    );
    assert!(marked.canonical_memory_ids.is_empty());
    let cross_page = child(
        11,
        "system_notification",
        "internal",
        [
            "beichen.runtime",
            "beichen.runtime.lifecycle",
            "runtime-lifecycle-v1",
            "runtime-lifecycle-v1",
        ],
    );
    let cross_page = store
        .ingest_formal_memory_page(FormalMemoryM01PageRequest {
            entries: vec![cross_page],
            source_cursor: 10,
            next_source_cursor: 11,
            source_high_watermark: 11,
            ..request
        })
        .expect("valid formal-memory test page should ingest");
    assert_eq!(
        (
            cross_page.inserted_count,
            cross_page.formal_memory_inserted_count
        ),
        (1, 0)
    );
    let serialized: Value = inspect.query_one("SELECT row_to_json(origin) FROM yichen_xingshi.formal_memory_m01_origins origin WHERE origin_m01_seq=1", &[]).expect("test database query should return a row").get(0);
    assert_eq!(serialized["audit_job_id"], JOB);
    let decoded: Option<String> = inspect.query_one("SELECT memory_id FROM json_populate_record(NULL::yichen_xingshi.formal_memory_m01_origins, ($1::text)::json)", &[&serialized.to_string()]).expect("test database query should return a row").get(0);
    assert!(decoded.is_none());
    let mut transaction = inspect
        .transaction()
        .expect("database inspection transaction should start");
    super::validate_restored_workspace(&mut transaction, WORKSPACE, &BTreeSet::new())
        .expect("audit-only workspace should pass restore validation");
    transaction
        .rollback()
        .expect("database inspection transaction should roll back");
    drop(inspect);
    drop(store);
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("test PostgreSQL cluster should stop cleanly");
    std::fs::remove_dir_all(root).expect("temporary test root should be removed");
}

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME; creates an isolated PostgreSQL cluster"]
fn relationship_projection_rebuild_keeps_person_ids_and_drops_synthetic_edge_provenance() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_millis() as u64;
    let root = std::env::temp_dir().join(format!(
        "yichen-relationship-projection-rebuild-{}-{now}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).expect("temporary root");
    let root = root.canonicalize().expect("canonical temporary root");
    let credential = BootstrapCredential::from_secret("f".repeat(64)).expect("credential");
    PostgresClusterInitializer::new(&runtime, root.join("cluster"))
        .expect("initializer")
        .initialize(&credential)
        .expect("initialize cluster");
    let mut manager =
        PostgresProcessManager::new(&runtime, root.join("cluster"), credential).expect("manager");
    manager.start().expect("start cluster");
    let catalog = manager.database_catalog().expect("catalog");
    let key = WorkspaceDatabaseKey::new("f".repeat(32)).expect("workspace database key");
    let target = DatabaseTarget::workspace(&key);
    catalog
        .ensure_workspace_database(&key)
        .expect("workspace database");
    catalog
        .apply_migrations(
            &target,
            &xingshi_formal_migration_set().expect("formal migrations"),
        )
        .expect("apply migrations");
    let mut inspect = catalog.connect(&target).expect("inspection connection");
    let workspace = "workspace-relationship-projection-rebuild";

    inspect
        .execute(
            "INSERT INTO yichen_xingshi.formal_runs
                (run_id,job_id,workspace_id,task_kind,period_key,generation,
                 supersedes_run_id,supersession_kind,trigger_kind,status,timezone_name,
                 window_start_unix_ms,window_end_exclusive_unix_ms,graph_id,graph_hash,
                 binding_version,prompt_bundle_hash,output_contract_version,route_json,
                 source_manifest_sha256,source_fingerprint_sha256,error_code,revision,
                 created_at_unix_ms,updated_at_unix_ms)
             VALUES('formal-run-relationship-rebuild','formal-job-relationship-rebuild',$1,
                    'weekly_journal','2026-W35',1,NULL,NULL,'manual','completed',
                    'Asia/Hong_Kong',1000,2000,'graph',repeat('a',64),1,repeat('b',64),1,
                    '{}'::jsonb,NULL,NULL,NULL,1,1000,2000)",
            &[&workspace],
        )
        .expect("formal source run");
    for person_id in ["PID_REBUILD_SOURCE", "PID_REBUILD_TARGET"] {
        inspect
            .execute(
                "INSERT INTO yichen_xingshi.relationship_person_identity_registry
                    (workspace_id,person_id,identity_kind,lifecycle_status,created_at_unix_ms)
                 VALUES($1,$2,'current','active',1000)",
                &[&workspace, &person_id],
            )
            .expect("person identity");
    }
    inspect
        .execute(
            "INSERT INTO yichen_xingshi.relationship_records
                (workspace_id,record_id,occurred_week,source_refs_json,origin_run_id,
                 origin_step_id,origin_item_index,revision,
                 created_at_unix_ms,updated_at_unix_ms,person_id,
                 objective_identity_attributes_json,channel_identity_index_json,
                 objective_relationships_json,subjective_relationships_json,
                 subjective_affinity,knowledge_and_experiences_json,long_term_summary,
                 temporary_notes,person_relationships_json,permission_group_id,
                 creation_provenance_kind,creation_bootstrap_ref)
             VALUES($1,'relationship-record-source','2026-W35',
                    '[\"20260827-010203004+0800-000000001A\"]'::jsonb,
                    'formal-run-relationship-rebuild','relationship-step',0,7,1000,1000,
                    'PID_REBUILD_SOURCE','{\"real_name\":\"Source\"}'::jsonb,
                    '{\"test:rebuild-source\":\"source\"}'::jsonb,
                    '[]'::jsonb,'[]'::jsonb,0,'[]'::jsonb,
                    'Source 是人物投影重建测试中的已确认来源人物。',NULL,
                    '[{\"target_person_id\":\"PID_REBUILD_TARGET\",\"relation_labels\":[\"friend\"],\"source_refs\":[\"20260827-010203004+0800-000000001A\"]}]'::jsonb,
                    'PGR_YBDTZ40HBXKQJP8HKRX4YXYQNP','formal_run',NULL)",
            &[&workspace],
        )
        .expect("source relationship row");
    inspect
        .execute(
            "INSERT INTO yichen_xingshi.relationship_records
                (workspace_id,record_id,occurred_week,source_refs_json,origin_run_id,
                 origin_step_id,origin_item_index,revision,
                 created_at_unix_ms,updated_at_unix_ms,person_id,
                 objective_identity_attributes_json,channel_identity_index_json,
                 objective_relationships_json,subjective_relationships_json,
                 subjective_affinity,knowledge_and_experiences_json,long_term_summary,
                 temporary_notes,person_relationships_json,permission_group_id,
                 creation_provenance_kind,creation_bootstrap_ref)
             VALUES($1,'relationship-record-target','2026-W35',
                    '[\"20260827-010203004+0800-000000001A\"]'::jsonb,
                    'formal-run-relationship-rebuild','relationship-step',1,3,1000,1000,
                    'PID_REBUILD_TARGET','{\"real_name\":\"Target\"}'::jsonb,
                    '{\"test:rebuild-target\":\"target\"}'::jsonb,
                    '[]'::jsonb,'[]'::jsonb,0,'[]'::jsonb,
                    'Target 是人物投影重建测试中的已确认目标人物。',NULL,
                    '[]'::jsonb,'PGR_YBDTZ40HBXKQJP8HKRX4YXYQNP','formal_run',NULL)",
            &[&workspace],
        )
        .expect("target relationship row");

    let mut transaction = inspect.transaction().expect("rebuild transaction");
    super::rebuild_person_projections_from_authoritative_rows(&mut transaction, workspace)
        .expect("rebuild relationship projections");
    transaction.commit().expect("commit rebuild");

    let edge = inspect
        .query_one(
            "SELECT edge.target_record_id, target.person_id, edge.origin_run_id,
                    edge.origin_step_id, edge.origin_item_index, edge.mutation_id,
                    edge.relation_labels_json, edge.source_refs_json
             FROM yichen_xingshi.relationship_person_edges AS edge
             JOIN yichen_xingshi.relationship_records AS target
               ON target.workspace_id = edge.workspace_id
              AND target.record_id = edge.target_record_id
             WHERE edge.workspace_id = $1
               AND edge.source_record_id = 'relationship-record-source'",
            &[&workspace],
        )
        .expect("rebuilt edge");
    assert_eq!(
        edge.get::<_, String>("target_record_id"),
        "relationship-record-target"
    );
    assert_eq!(edge.get::<_, String>("person_id"), "PID_REBUILD_TARGET");
    assert_eq!(edge.get::<_, Option<String>>("origin_run_id"), None);
    assert_eq!(edge.get::<_, Option<String>>("origin_step_id"), None);
    assert_eq!(edge.get::<_, Option<i32>>("origin_item_index"), None);
    assert_eq!(edge.get::<_, Option<String>>("mutation_id"), None);
    assert_eq!(
        edge.get::<_, Value>("relation_labels_json"),
        json!(["friend"])
    );
    assert_eq!(
        edge.get::<_, Value>("source_refs_json"),
        json!(["20260827-010203004+0800-000000001A"])
    );

    // Restored-workspace validation must use the authoritative relationship
    // identity index, then agree with the rebuilt account bindings above.
    let mut validation = inspect
        .transaction()
        .expect("restore validation transaction");
    super::validate_restored_workspace(
        &mut validation,
        workspace,
        &BTreeSet::from(["formal-run-relationship-rebuild".to_owned()]),
    )
    .expect("rebuilt relationship projections validate after restore");
    validation.rollback().expect("rollback restore validation");

    drop(inspect);
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("stop cluster");
    std::fs::remove_dir_all(root).expect("remove temporary root");
}
