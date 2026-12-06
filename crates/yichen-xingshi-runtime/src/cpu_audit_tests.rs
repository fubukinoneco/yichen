use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::json;
use yichen_contracts::{JobQueueLimits, TaskProgress, TraceContext};
use yichen_jobs::{PostgresJobQueue, job_migration_set};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_postgres_win_spawn::ProcessTimesHandle;
use yichen_runtime::StopReason;

use crate::{
    BackupRequest, BarrierStatus, ClaimPeriodDisposition, ClaimPeriodRequest, FinishStepRequest,
    FormalBarrierKind, FormalExecutionLeaseFence, FormalMemoryM01PageEntry,
    FormalMemoryM01PageRequest, FormalRunRecord, FormalRunStatus, FormalStepKind, FormalStepStatus,
    FormalTaskKind, OrganizerWriteLeaseRequest, OrganizerWriteScope, PostgresXingshiFormalStore,
    ReadingIncrementSnapshotRequest, RecordBarrierRequest, ReleaseOrganizerWriteLeaseRequest,
    RuntimeBusinessQueryRequest, StartStepRequest, UpsertFormalSettingsRequest,
    XINGSHI_FORMAL_BINDING_PROFILE_ID, XingshiJsonlBackupService, beichen_governance_migration_set,
    enqueue_formal_job, xingshi_formal_migration_set,
};

const WRITE_CALLS: u32 = 8;
const ROWS_PER_WRITE: u32 = 8;
const READ_CALLS: u32 = 32;
const PAGE_CALLS: u32 = 64;
const BACKUP_CALLS: u32 = 4;
const BODY_BYTES_1X: usize = 8 * 1024;
const BODY_BYTES_4X: usize = 4 * BODY_BYTES_1X;
const MAX_OUTPUT_BYTES: u32 = 1_048_576;
const PAGE_MAX_OUTPUT_BYTES: u32 = 40_960;
const CPU_QUANTUM_NOTE: &str = "Windows scheduling commonly advances process CPU in about 15.625 ms quanta; a batch below that resolution is reported as below-resolution, not zero-cost.";

#[derive(Clone, Copy)]
struct Profile {
    name: &'static str,
    workspace_id: &'static str,
    body_bytes: usize,
}

const PROFILES: [Profile; 2] = [
    Profile {
        name: "body_1x",
        workspace_id: "workspace-cpu-audit-normal",
        body_bytes: BODY_BYTES_1X,
    },
    Profile {
        name: "body_4x",
        workspace_id: "workspace-cpu-audit-four-x",
        body_bytes: BODY_BYTES_4X,
    },
];

#[derive(Debug, Serialize)]
struct CpuAuditReport {
    schema_version: u32,
    rust_profile: &'static str,
    cpu_unit: &'static str,
    timer_note: &'static str,
    excluded_from_measurement: [&'static str; 3],
    measurements: Vec<StageMetric>,
}

#[derive(Debug, Serialize)]
struct StageMetric {
    profile: &'static str,
    stage: &'static str,
    calls: u32,
    logical_rows: u64,
    logical_input_bytes: u64,
    logical_output_bytes: u64,
    wall_millis: f64,
    client_cpu_millis: u64,
    postgres_backend_cpu_millis: u64,
    client_cpu_below_resolution: bool,
    postgres_cpu_below_resolution: bool,
}

#[derive(Clone, Copy, Default)]
struct WorkTotals {
    rows: u64,
    input_bytes: u64,
    output_bytes: u64,
}

#[derive(Clone, Copy)]
struct ProcessCpuSample {
    client_100ns: u64,
    postgres_100ns: u64,
}

#[derive(Clone, Copy, Default)]
struct TimingTotal {
    wall_nanos: u128,
    client_cpu_ms: u64,
    postgres_cpu_ms: u64,
}

impl TimingTotal {
    fn add(&mut self, other: Self) {
        self.wall_nanos = self.wall_nanos.saturating_add(other.wall_nanos);
        self.client_cpu_ms = self.client_cpu_ms.saturating_add(other.client_cpu_ms);
        self.postgres_cpu_ms = self.postgres_cpu_ms.saturating_add(other.postgres_cpu_ms);
    }
}

struct CpuSampler {
    client: ProcessTimesHandle,
    postgres: Vec<ProcessTimesHandle>,
}

impl CpuSampler {
    fn new(postgres_pids: Vec<u32>) -> Result<Self, String> {
        if postgres_pids.is_empty() {
            return Err("no PostgreSQL backend PIDs were discovered".to_owned());
        }
        Ok(Self {
            client: ProcessTimesHandle::open(std::process::id())
                .map_err(|error| format!("open Rust test process CPU handle: {error}"))?,
            postgres: postgres_pids
                .into_iter()
                .map(|pid| {
                    ProcessTimesHandle::open(pid)
                        .map_err(|error| format!("open PostgreSQL backend {pid}: {error}"))
                })
                .collect::<Result<Vec<_>, _>>()?,
        })
    }

    fn sample(&mut self) -> Result<ProcessCpuSample, String> {
        // Read the client first so the following PostgreSQL handle reads are
        // outside the client value. GetProcessTimes performs no process scan.
        let client_100ns = self
            .client
            .accumulated_cpu_time_100ns()
            .map_err(|error| format!("read Rust test process CPU time: {error}"))?;
        let mut postgres_100ns = 0_u64;
        for process in &self.postgres {
            postgres_100ns = postgres_100ns.saturating_add(
                process
                    .accumulated_cpu_time_100ns()
                    .map_err(|error| format!("read PostgreSQL backend CPU time: {error}"))?,
            );
        }
        Ok(ProcessCpuSample {
            client_100ns,
            postgres_100ns,
        })
    }

    fn measure<T>(&mut self, action: impl FnOnce() -> T) -> Result<(T, TimingTotal), String> {
        let before = self.sample()?;
        let started = Instant::now();
        let value = action();
        let wall_nanos = started.elapsed().as_nanos();
        let after = self.sample()?;
        Ok((
            value,
            TimingTotal {
                wall_nanos,
                client_cpu_ms: after.client_100ns.saturating_sub(before.client_100ns) / 10_000,
                postgres_cpu_ms: after.postgres_100ns.saturating_sub(before.postgres_100ns)
                    / 10_000,
            },
        ))
    }
}

fn sized_entry(seq: u64, body_bytes: usize) -> FormalMemoryM01PageEntry {
    let information_id = format!("cpu-audit-information-{seq}");
    let final_hash = format!("{seq:064x}");
    FormalMemoryM01PageEntry {
        origin_m01_seq: seq,
        information_id: information_id.clone(),
        final_hash: final_hash.clone(),
        journal_content_hash: "b".repeat(64),
        inline_snapshot: json!({
            "schema_name": "beichen.final_standard_information",
            "schema_version": "1.0",
            "information_id": information_id,
            "final_hash": final_hash,
            "category": "human_message",
            "direction": "inbound",
            "received_at": "2026-09-21T08:00:00+08:00",
            "experience_order": seq,
            "path": {"ingress_domain": "external_channel", "stable_endpoint": "qq:cpu-audit", "activity_scope": "room"},
            "actor": {"kind": "human", "channel_account_id": "cpu-audit-user"},
            "target": {"kind": "direct_session", "target_id": "cpu-audit-target", "thread_id": "cpu-audit-thread"},
            "audience": {"visibility": "direct", "channel_account_ids": ["cpu-audit-user"]},
            "content": [{"kind": "text", "part_id": "p1", "text": "x".repeat(body_bytes)}],
            "relations": [],
            "runtime": {"run_id": "cpu-audit-run"},
            "identity": {"status": "resolved", "revision": "v1", "evidence": [{"provider": "test", "evidence_id": "identity"}], "canonical_subject_id": "cpu-audit-user"},
            "governance": {"status": "resolved", "revision": "v1", "evidence": [{"provider": "test", "evidence_id": "governance"}], "administrative_identity": false},
            "completeness": {"status": "complete", "reasons": []},
            "source_proof": {"adapter": "qq", "connector_id": "qq", "protocol": "qq", "normalization_version": "cpu-audit-v1", "external_message_id": format!("cpu-message-{seq}")},
            "raw_evidence": {"status": "durable", "sha256": "c".repeat(64), "reference": format!("cpu-evidence-{seq}")},
            "source_revision": "cpu-audit-v1"
        }),
    }
}

fn metric(
    profile: Profile,
    stage: &'static str,
    calls: u32,
    work: WorkTotals,
    timing: TimingTotal,
) -> StageMetric {
    StageMetric {
        profile: profile.name,
        stage,
        calls,
        logical_rows: work.rows,
        logical_input_bytes: work.input_bytes,
        logical_output_bytes: work.output_bytes,
        wall_millis: timing.wall_nanos as f64 / 1_000_000.0,
        client_cpu_millis: timing.client_cpu_ms,
        postgres_backend_cpu_millis: timing.postgres_cpu_ms,
        client_cpu_below_resolution: timing.client_cpu_ms < 16,
        postgres_cpu_below_resolution: timing.postgres_cpu_ms < 16,
    }
}

fn claim_backup_run(
    store: &PostgresXingshiFormalStore,
    profile: Profile,
    suffix: &str,
    period_key: &str,
    now_unix_ms: u64,
) -> FormalRunRecord {
    let result = store
        .claim_period(ClaimPeriodRequest {
            run_id: format!("cpu-backup-run-{}-{suffix}", profile.name),
            job_id: format!("cpu-backup-job-{}-{suffix}", profile.name),
            workspace_id: profile.workspace_id.to_owned(),
            task_kind: FormalTaskKind::MonthlyBackup,
            period_key: period_key.to_owned(),
            trigger_kind: "manual".to_owned(),
            timezone_name: "UTC".to_owned(),
            window_start_unix_ms: now_unix_ms,
            window_end_exclusive_unix_ms: now_unix_ms + 1,
            graph_id: "cpu-audit-backup".to_owned(),
            graph_hash: "1".repeat(64),
            binding_version: 1,
            prompt_bundle_hash: "2".repeat(64),
            output_contract_version: 1,
            route: json!({"channel_id": "cpu-audit", "model_id": "none", "generation": 1}),
            source_selection: None,
            supersession_kind: None,
            supersedes_run_id: None,
            source_fingerprint_sha256: None,
            now_unix_ms,
        })
        .expect("claim CPU audit backup period");
    assert_eq!(result.disposition, ClaimPeriodDisposition::Claimed);
    result.run
}

fn claim_backup_step(
    store: &PostgresXingshiFormalStore,
    queue: &PostgresJobQueue,
    run: &FormalRunRecord,
    worker_id: &str,
    now_unix_ms: u64,
    trace_seed: u64,
) -> FormalExecutionLeaseFence {
    let trace = TraceContext::root(format!("{trace_seed:032x}"), format!("{trace_seed:016x}"))
        .expect("CPU audit trace");
    enqueue_formal_job(queue, run, trace, "cpu-audit-backup", now_unix_ms)
        .expect("enqueue CPU audit backup");
    let limits = JobQueueLimits {
        max_concurrent: 1,
        lease_duration_ms: 600_000,
    };
    let preflight = queue
        .claim(worker_id, now_unix_ms + 1, &limits)
        .expect("claim CPU audit preflight")
        .expect("CPU audit preflight lease");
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
            .expect("CPU audit preflight step")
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
        .expect("start CPU audit preflight");
    store
        .finish_step_fenced(
            FinishStepRequest {
                run_id: run.run_id.clone(),
                step_id: preflight_fence.step_id.clone(),
                attempt: preflight_fence.attempt,
                input_sha256: input_sha256.clone(),
                status: FormalStepStatus::Completed,
                output_sha256: Some("4".repeat(64)),
                output_artifact_ref: Some("cpu-audit-preflight".to_owned()),
                beichen_run_id: None,
                error_code: None,
                now_unix_ms: now_unix_ms + 2,
            },
            &preflight_fence,
        )
        .expect("finish CPU audit preflight");
    queue
        .complete_step(
            &run.job_id,
            worker_id,
            now_unix_ms + 2,
            TaskProgress::new(1, Some(3), None).expect("CPU audit preflight progress"),
        )
        .expect("complete CPU audit preflight");
    let backup = queue
        .claim(worker_id, now_unix_ms + 3, &limits)
        .expect("claim CPU audit backup")
        .expect("CPU audit backup lease");
    let step = backup
        .job
        .steps
        .iter()
        .find(|step| step.step_id == "02-backup")
        .expect("CPU audit backup step");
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
        .expect("start CPU audit backup");
    fence
}

fn finalize_backup_run(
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
                status: BarrierStatus::Satisfied,
                evidence: json!({"kind": "cpu_audit"}),
                now_unix_ms,
            },
            backup_fence,
        )
        .expect("record CPU audit backup barrier");
    store
        .finish_step_fenced(
            FinishStepRequest {
                run_id: run.run_id.clone(),
                step_id: backup_fence.step_id.clone(),
                attempt: backup_fence.attempt,
                input_sha256: "3".repeat(64),
                status: FormalStepStatus::Completed,
                output_sha256: Some("5".repeat(64)),
                output_artifact_ref: Some("cpu-audit-backup".to_owned()),
                beichen_run_id: None,
                error_code: None,
                now_unix_ms: now_unix_ms + 1,
            },
            backup_fence,
        )
        .expect("finish CPU audit backup");
    let limits = JobQueueLimits {
        max_concurrent: 1,
        lease_duration_ms: 600_000,
    };
    queue
        .complete_step(
            &run.job_id,
            &backup_fence.worker_id,
            now_unix_ms + 2,
            TaskProgress::new(2, Some(3), None).expect("CPU audit backup progress"),
        )
        .expect("complete CPU audit backup queue step");
    let finalize_worker = format!("cpu-finalize-{}", run.run_id);
    let finalize_lease = queue
        .claim(&finalize_worker, now_unix_ms + 3, &limits)
        .expect("claim CPU audit finalize")
        .expect("CPU audit finalize lease");
    let finalize_fence = FormalExecutionLeaseFence {
        job_id: run.job_id.clone(),
        worker_id: finalize_worker.clone(),
        step_id: "03-finalize".to_owned(),
        step_kind: FormalStepKind::Finalize,
        attempt: finalize_lease
            .job
            .steps
            .iter()
            .find(|step| step.step_id == "03-finalize")
            .expect("CPU audit finalize step")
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
        .expect("start CPU audit finalize");
    store
        .finalize_run_fenced(
            &run.run_id,
            FormalRunStatus::Completed,
            json!({"kind": "cpu_audit"}),
            &finalize_fence,
            now_unix_ms + 4,
        )
        .expect("finalize CPU audit run");
    queue
        .complete_step(
            &run.job_id,
            &finalize_worker,
            now_unix_ms + 5,
            TaskProgress::new(3, Some(3), None).expect("CPU audit finalize progress"),
        )
        .expect("complete CPU audit finalize queue step");
}

fn directory_bytes(path: &Path) -> u64 {
    std::fs::read_dir(path)
        .expect("read CPU audit backup directory")
        .map(|entry| {
            let entry = entry.expect("read CPU audit backup entry");
            let metadata = entry.metadata().expect("read CPU audit backup metadata");
            if metadata.is_dir() {
                directory_bytes(&entry.path())
            } else {
                metadata.len()
            }
        })
        .sum()
}

fn write_one_outside_measurement(
    store: &PostgresXingshiFormalStore,
    profile: Profile,
    seq: u64,
    now_unix_ms: u64,
) {
    let lease_id = format!("cpu-change-lease-{seq}");
    let holder_id = "cpu-audit-change-writer";
    store
        .acquire_organizer_write_lease(OrganizerWriteLeaseRequest {
            workspace_id: profile.workspace_id.to_owned(),
            lease_id: lease_id.clone(),
            holder_id: holder_id.to_owned(),
            scope: OrganizerWriteScope::FormalMemory,
            lease_duration_ms: 60_000,
            now_unix_ms,
        })
        .expect("acquire CPU audit change lease")
        .expect("CPU audit change lease acquired");
    store
        .ingest_formal_memory_page(FormalMemoryM01PageRequest {
            workspace_id: profile.workspace_id.to_owned(),
            write_lease_id: lease_id.clone(),
            source_cursor: seq - 1,
            next_source_cursor: seq,
            source_high_watermark: seq,
            entries: vec![sized_entry(seq, profile.body_bytes)],
            ingested_at_unix_ms: now_unix_ms + 1,
        })
        .expect("write CPU audit backup change");
    store
        .release_organizer_write_lease(ReleaseOrganizerWriteLeaseRequest {
            workspace_id: profile.workspace_id.to_owned(),
            lease_id,
            holder_id: holder_id.to_owned(),
            released_at_unix_ms: now_unix_ms + 2,
        })
        .expect("release CPU audit change lease");
}

fn audit_profile(
    profile: Profile,
    store: &PostgresXingshiFormalStore,
    queue: &PostgresJobQueue,
    backup: &XingshiJsonlBackupService,
    sampler: &mut CpuSampler,
    now: u64,
) -> Vec<StageMetric> {
    let lease_id = format!("cpu-write-lease-{}", profile.name);
    let holder_id = "cpu-audit-writer";
    store
        .acquire_organizer_write_lease(OrganizerWriteLeaseRequest {
            workspace_id: profile.workspace_id.to_owned(),
            lease_id: lease_id.clone(),
            holder_id: holder_id.to_owned(),
            scope: OrganizerWriteScope::FormalMemory,
            lease_duration_ms: 600_000,
            now_unix_ms: now,
        })
        .expect("acquire CPU audit write lease")
        .expect("CPU audit write lease acquired");
    store
        .ingest_formal_memory_page(FormalMemoryM01PageRequest {
            workspace_id: profile.workspace_id.to_owned(),
            write_lease_id: lease_id.clone(),
            source_cursor: 0,
            next_source_cursor: 1,
            source_high_watermark: 1,
            entries: vec![sized_entry(1, profile.body_bytes)],
            ingested_at_unix_ms: now + 1,
        })
        .expect("warm CPU audit organizer write");

    let mut serialized_input_bytes = 0_u64;
    let ((), write_timing) = sampler
        .measure(|| {
            for call in 0..WRITE_CALLS {
                let first_seq = 2 + u64::from(call * ROWS_PER_WRITE);
                let entries = (0..ROWS_PER_WRITE)
                    .map(|offset| sized_entry(first_seq + u64::from(offset), profile.body_bytes))
                    .collect::<Vec<_>>();
                serialized_input_bytes = serialized_input_bytes.saturating_add(
                    entries
                        .iter()
                        .map(|entry| {
                            u64::try_from(
                                serde_json::to_vec(entry)
                                    .expect("serialize CPU audit input")
                                    .len(),
                            )
                            .expect("CPU audit input length")
                        })
                        .sum::<u64>(),
                );
                store
                    .ingest_formal_memory_page(FormalMemoryM01PageRequest {
                        workspace_id: profile.workspace_id.to_owned(),
                        write_lease_id: lease_id.clone(),
                        source_cursor: first_seq - 1,
                        next_source_cursor: first_seq + u64::from(ROWS_PER_WRITE) - 1,
                        source_high_watermark: first_seq + u64::from(ROWS_PER_WRITE) - 1,
                        entries,
                        ingested_at_unix_ms: now + 2 + u64::from(call),
                    })
                    .expect("measured CPU audit organizer write");
            }
        })
        .expect("CPU timer must be available for organizer write");
    store
        .release_organizer_write_lease(ReleaseOrganizerWriteLeaseRequest {
            workspace_id: profile.workspace_id.to_owned(),
            lease_id,
            holder_id: holder_id.to_owned(),
            released_at_unix_ms: now + 100,
        })
        .expect("release CPU audit write lease");

    let mut read_work = WorkTotals::default();
    store
        .read_formal_memory_increment_fenced(ReadingIncrementSnapshotRequest {
            workspace_id: profile.workspace_id.to_owned(),
            fence_id: format!("cpu-read-warm-{}", profile.name),
            holder_id: "cpu-audit-reader".to_owned(),
            lease_duration_ms: 60_000,
            history_generation: None,
            after_origin_m01_seq: 0,
            max_records: 1,
            max_output_bytes: MAX_OUTPUT_BYTES,
            now_unix_ms: now + 110,
        })
        .expect("warm CPU audit hydrated read");
    let ((), read_timing) = sampler
        .measure(|| {
            for call in 0..READ_CALLS {
                let result = store
                    .read_formal_memory_increment_fenced(ReadingIncrementSnapshotRequest {
                        workspace_id: profile.workspace_id.to_owned(),
                        fence_id: format!("cpu-read-{}-{call}", profile.name),
                        holder_id: "cpu-audit-reader".to_owned(),
                        lease_duration_ms: 60_000,
                        history_generation: None,
                        after_origin_m01_seq: 0,
                        max_records: 1,
                        max_output_bytes: MAX_OUTPUT_BYTES,
                        now_unix_ms: now + 120 + u64::from(call),
                    })
                    .expect("measured CPU audit hydrated read");
                read_work.rows = read_work.rows.saturating_add(result.records.len() as u64);
                read_work.output_bytes = read_work.output_bytes.saturating_add(
                    u64::try_from(
                        serde_json::to_vec(&result)
                            .expect("serialize CPU audit hydrated read")
                            .len(),
                    )
                    .expect("CPU audit hydrated read length"),
                );
            }
        })
        .expect("CPU timer must be available for hydrated read");

    let page_request = RuntimeBusinessQueryRequest {
        workspace_id: profile.workspace_id.to_owned(),
        dataset: "formal_memory".to_owned(),
        query_text: None,
        organization_id: None,
        activity_scope: None,
        limit: 1,
        offset: 0,
        max_output_bytes: PAGE_MAX_OUTPUT_BYTES,
    };
    store
        .query_business(&page_request)
        .expect("warm CPU audit ordinary page");
    let mut page_work = WorkTotals::default();
    let ((), page_timing) = sampler
        .measure(|| {
            for _ in 0..PAGE_CALLS {
                let value = store
                    .query_business(&page_request)
                    .expect("measured CPU audit ordinary page");
                page_work.rows = page_work.rows.saturating_add(
                    value["records"]
                        .as_array()
                        .expect("CPU audit page records")
                        .len() as u64,
                );
                page_work.output_bytes = page_work.output_bytes.saturating_add(
                    u64::try_from(
                        serde_json::to_vec(&value)
                            .expect("serialize CPU audit ordinary page")
                            .len(),
                    )
                    .expect("CPU audit ordinary page length"),
                );
            }
        })
        .expect("CPU timer must be available for ordinary page");

    let baseline_now = now + 1_000;
    let baseline = claim_backup_run(store, profile, "baseline", "2026-01", baseline_now);
    let baseline_fence = claim_backup_step(
        store,
        queue,
        &baseline,
        &format!("cpu-baseline-worker-{}", profile.name),
        baseline_now + 10,
        baseline_now,
    );
    backup
        .create_incremental_backup_fenced(
            BackupRequest {
                backup_id: format!("xcpu_backup_{}_baseline", profile.name),
                run_id: baseline.run_id.clone(),
                workspace_id: profile.workspace_id.to_owned(),
                period_key: baseline.period_key.clone(),
                created_at_unix_ms: baseline.created_at_unix_ms,
            },
            &baseline_fence,
            baseline.created_at_unix_ms,
        )
        .expect("warm CPU audit baseline backup");
    finalize_backup_run(store, queue, &baseline, &baseline_fence, baseline_now + 20);

    let mut zero_timing = TimingTotal::default();
    let mut zero_work = WorkTotals::default();
    for call in 0..BACKUP_CALLS {
        let call_now = now + 2_000 + u64::from(call) * 100;
        let run = claim_backup_run(
            store,
            profile,
            &format!("zero-{call}"),
            &format!("2026-{:02}", call + 2),
            call_now,
        );
        let fence = claim_backup_step(
            store,
            queue,
            &run,
            &format!("cpu-zero-worker-{}-{call}", profile.name),
            call_now + 10,
            call_now,
        );
        let (receipt, timing) = sampler
            .measure(|| {
                backup
                    .create_incremental_backup_fenced(
                        BackupRequest {
                            backup_id: format!("xcpu_backup_{}_zero_{call}", profile.name),
                            run_id: run.run_id.clone(),
                            workspace_id: profile.workspace_id.to_owned(),
                            period_key: run.period_key.clone(),
                            created_at_unix_ms: run.created_at_unix_ms,
                        },
                        &fence,
                        run.created_at_unix_ms,
                    )
                    .expect("measured zero-change CPU audit backup")
            })
            .expect("CPU timer must be available for zero-change backup");
        zero_timing.add(timing);
        zero_work.rows = zero_work.rows.saturating_add(receipt.manifest.change_count);
        zero_work.output_bytes = zero_work
            .output_bytes
            .saturating_add(directory_bytes(Path::new(&receipt.directory)));
        finalize_backup_run(store, queue, &run, &fence, call_now + 20);
    }

    let mut changed_timing = TimingTotal::default();
    let mut changed_work = WorkTotals::default();
    let first_change_seq = 2 + u64::from(WRITE_CALLS * ROWS_PER_WRITE);
    for call in 0..BACKUP_CALLS {
        let call_now = now + 3_000 + u64::from(call) * 100;
        let seq = first_change_seq + u64::from(call);
        let changed_entry = sized_entry(seq, profile.body_bytes);
        changed_work.input_bytes = changed_work.input_bytes.saturating_add(
            u64::try_from(
                serde_json::to_vec(&changed_entry)
                    .expect("serialize CPU audit changed backup input")
                    .len(),
            )
            .expect("CPU audit changed backup input length"),
        );
        write_one_outside_measurement(store, profile, seq, call_now);
        let run = claim_backup_run(
            store,
            profile,
            &format!("changed-{call}"),
            &format!("2026-{:02}", call + 6),
            call_now + 10,
        );
        let fence = claim_backup_step(
            store,
            queue,
            &run,
            &format!("cpu-changed-worker-{}-{call}", profile.name),
            call_now + 20,
            call_now + 10,
        );
        let (receipt, timing) = sampler
            .measure(|| {
                backup
                    .create_incremental_backup_fenced(
                        BackupRequest {
                            backup_id: format!("xcpu_backup_{}_changed_{call}", profile.name),
                            run_id: run.run_id.clone(),
                            workspace_id: profile.workspace_id.to_owned(),
                            period_key: run.period_key.clone(),
                            created_at_unix_ms: run.created_at_unix_ms,
                        },
                        &fence,
                        run.created_at_unix_ms,
                    )
                    .expect("measured changed CPU audit backup")
            })
            .expect("CPU timer must be available for changed backup");
        changed_timing.add(timing);
        changed_work.rows = changed_work
            .rows
            .saturating_add(receipt.manifest.change_count);
        changed_work.output_bytes = changed_work
            .output_bytes
            .saturating_add(directory_bytes(Path::new(&receipt.directory)));
        finalize_backup_run(store, queue, &run, &fence, call_now + 30);
    }

    vec![
        metric(
            profile,
            "organizer_write",
            WRITE_CALLS,
            WorkTotals {
                rows: u64::from(WRITE_CALLS * ROWS_PER_WRITE),
                input_bytes: serialized_input_bytes,
                output_bytes: 0,
            },
            write_timing,
        ),
        metric(
            profile,
            "hydrated_increment_read",
            READ_CALLS,
            read_work,
            read_timing,
        ),
        metric(
            profile,
            "ordinary_record_page",
            PAGE_CALLS,
            page_work,
            page_timing,
        ),
        metric(
            profile,
            "incremental_backup_no_new_memory",
            BACKUP_CALLS,
            zero_work,
            zero_timing,
        ),
        metric(
            profile,
            "incremental_backup_with_change",
            BACKUP_CALLS,
            changed_work,
            changed_timing,
        ),
    ]
}

#[test]
#[ignore = "diagnostic: requires YICHEN_POSTGRES_RUNTIME and measures one isolated PostgreSQL cluster"]
fn formal_memory_cpu_audit_one_cluster() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_millis() as u64;
    let root = std::env::temp_dir().join(format!(
        "yichen-formal-cpu-audit-{}-{now}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).expect("create CPU audit temporary root");
    let root = root.canonicalize().expect("canonical CPU audit root");
    let credential = BootstrapCredential::from_secret("7".repeat(64)).expect("credential");
    PostgresClusterInitializer::new(&runtime, root.join("cluster"))
        .expect("CPU audit initializer")
        .initialize(&credential)
        .expect("initialize CPU audit cluster");
    let mut manager = PostgresProcessManager::new(&runtime, root.join("cluster"), credential)
        .expect("CPU audit manager");
    manager.start().expect("start CPU audit cluster");

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let catalog = manager.database_catalog().expect("CPU audit catalog");
        let key = WorkspaceDatabaseKey::new("6".repeat(32)).expect("CPU audit database key");
        let target = DatabaseTarget::workspace(&key);
        catalog
            .ensure_workspace_database(&key)
            .expect("CPU audit database");
        catalog
            .apply_migrations(&target, &job_migration_set().expect("job migrations"))
            .expect("apply CPU audit job migrations");
        catalog
            .apply_migrations(
                &target,
                &xingshi_formal_migration_set().expect("formal migrations"),
            )
            .expect("apply CPU audit formal migrations");
        catalog
            .apply_migrations(
                &target,
                &beichen_governance_migration_set().expect("governance migrations"),
            )
            .expect("apply CPU audit governance migrations");
        let store = PostgresXingshiFormalStore::new(
            catalog.connect(&target).expect("CPU audit store client"),
        );
        let queue =
            PostgresJobQueue::new(catalog.connect(&target).expect("CPU audit queue client"));
        let backup = XingshiJsonlBackupService::new(
            catalog.connect(&target).expect("CPU audit backup client"),
            &root.join("backups"),
            "cpu-audit",
        )
        .expect("CPU audit backup service");
        for profile in PROFILES {
            store
                .upsert_settings(UpsertFormalSettingsRequest {
                    workspace_id: profile.workspace_id.to_owned(),
                    enabled: true,
                    timezone_name: "UTC".to_owned(),
                    binding_profile_id: XINGSHI_FORMAL_BINDING_PROFILE_ID.to_owned(),
                    expected_revision: None,
                    now_unix_ms: now,
                })
                .expect("CPU audit settings");
        }
        let mut inspect = catalog
            .connect(&target)
            .expect("CPU audit inspection client");
        let backend_pids = inspect
            .query(
                "SELECT pid FROM pg_stat_activity
                 WHERE datname = current_database() ORDER BY pid",
                &[],
            )
            .expect("query CPU audit PostgreSQL backend PIDs")
            .into_iter()
            .map(|row| {
                u32::try_from(row.get::<_, i32>("pid")).expect("positive PostgreSQL backend PID")
            })
            .collect::<Vec<_>>();
        let mut sampler = CpuSampler::new(backend_pids).expect("initialize process CPU timers");

        let mut measurements = Vec::new();
        for (index, profile) in PROFILES.into_iter().enumerate() {
            measurements.extend(audit_profile(
                profile,
                &store,
                &queue,
                &backup,
                &mut sampler,
                now + u64::try_from(index).expect("profile index") * 100_000,
            ));
        }
        let report = CpuAuditReport {
            schema_version: 1,
            rust_profile: if cfg!(debug_assertions) {
                "test-debug"
            } else {
                "release"
            },
            cpu_unit: "milliseconds of accumulated process CPU",
            timer_note: CPU_QUANTUM_NOTE,
            excluded_from_measurement: ["initdb", "schema/setup", "Rust compilation"],
            measurements,
        };
        println!(
            "CPU_AUDIT_JSON={}",
            serde_json::to_string(&report).expect("serialize CPU audit report")
        );
    }));

    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("stop CPU audit cluster");
    std::fs::remove_dir_all(&root).expect("remove CPU audit temporary root");
    if let Err(payload) = result {
        std::panic::resume_unwind(payload);
    }
}
