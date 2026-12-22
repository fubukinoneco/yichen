//! Opt-in PostgreSQL acceptance for bounded Xingshi historical-body retention.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use chrono::{Days, NaiveDate, TimeZone};
use chrono_tz::Asia::Hong_Kong;
use serde_json::{Value, json};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_xingshi_runtime::{
    BusinessMutationRequest, ClaimPeriodRequest, FormalMemoryM01PageEntry,
    FormalMemoryM01PageRequest, FormalMemoryMaintenanceAction, FormalMemoryMaintenanceRequest,
    FormalSourceSelection, FormalTaskKind, OrganizerWriteLeaseRequest, OrganizerWriteScope,
    PostgresHostBusinessBundleService, PostgresXingshiFormalStore,
    ReleaseOrganizerWriteLeaseRequest, VerifiedFormalMemoryMaintenanceReauth,
    XINGSHI_FORMAL_BINDING_PROFILE_ID, XingshiHistoryMaintenanceResult,
    formal_memory_maintenance_candidate_sha256, xingshi_formal_migration_set,
};

static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);
const WORKSPACE_ID: &str = "workspace-history-maintenance";
const ACTOR_PERSON_ID: &str = "PID_HISTORY_MAINTENANCE_ADMIN";

fn hash(value: u64) -> String {
    format!("{value:064x}")
}

fn m01_entry(sequence: u64, label: &str) -> FormalMemoryM01PageEntry {
    let information_id = format!("history-maintenance-information-{sequence}");
    let final_hash = hash(sequence);
    FormalMemoryM01PageEntry {
        origin_m01_seq: sequence,
        information_id: information_id.clone(),
        final_hash: final_hash.clone(),
        journal_content_hash: hash(sequence + 100),
        inline_snapshot: json!({
            "schema_name": "beichen.final_standard_information",
            "schema_version": "1.0",
            "information_id": information_id,
            "final_hash": final_hash,
            "category": "human_message",
            "direction": "inbound",
            "received_at": "2026-08-20T08:00:00+08:00",
            "sent_at": null,
            "observed_at": null,
            "experience_order": sequence,
            "path": {
                "ingress_domain": "yichen_native",
                "stable_endpoint": "beichen-global",
                "activity_scope": "history-maintenance"
            },
            "actor": {
                "kind": "human",
                "external_id": format!("history-user-{sequence}"),
                "display_name": label
            },
            "target": {
                "kind": "direct_session",
                "target_id": "history-maintenance-target",
                "thread_id": "history-maintenance-thread"
            },
            "audience": {
                "visibility": "direct",
                "channel_account_ids": [format!("history-user-{sequence}")]
            },
            "content": [{
                "kind": "text",
                "part_id": "part-1",
                "text": format!("Historical body for {label}.")
            }],
            "relations": [],
            "identity": {
                "status": "resolved",
                "revision": "identity-v1",
                "evidence": [{"provider": "acceptance", "evidence_id": "identity-proof"}],
                "canonical_subject_id": format!("history-user-{sequence}")
            },
            "governance": {
                "status": "resolved",
                "revision": "governance-v1",
                "evidence": [{"provider": "acceptance", "evidence_id": "governance-proof"}],
                "administrative_identity": true
            },
            "completeness": {"status": "complete", "reasons": []},
            "runtime": {"run_id": "history-maintenance-source-run"},
            "source_proof": {
                "adapter": "native",
                "connector_id": "desktop",
                "external_message_id": format!("history-message-{sequence}")
            },
            "raw_evidence": {
                "status": "durable",
                "sha256": hash(sequence + 200),
                "reference": format!("history-evidence-{sequence}")
            },
            "source_revision": "history-source-v1"
        }),
    }
}

fn claim_run(
    store: &PostgresXingshiFormalStore,
    run_id: &str,
    task_kind: FormalTaskKind,
    period_key: &str,
    now_unix_ms: u64,
    source_selection: Option<FormalSourceSelection>,
) -> String {
    let (window_start_unix_ms, window_end_exclusive_unix_ms) =
        if task_kind == FormalTaskKind::DailyEvent {
            daily_event_window(period_key)
        } else if matches!(task_kind, FormalTaskKind::WeeklyJournal | FormalTaskKind::MonthlyJournal) {
            yichen_xingshi_runtime::journal_period_window_unix_ms(task_kind, period_key, "Asia/Hong_Kong")
                .expect("journal fixture uses its natural local period")
        } else {
            (1, now_unix_ms + 1)
        };
    // Historical seeds are scheduled facts, not consecutive same-clock human
    // requests. The one source-selected freeze still uses the manual contract.
    let trigger_kind = if source_selection.is_some() { "manual" } else { "scheduled" };
    store
        .claim_period(ClaimPeriodRequest {
            run_id: run_id.to_owned(),
            job_id: format!("job-{run_id}"),
            workspace_id: WORKSPACE_ID.to_owned(),
            task_kind,
            period_key: period_key.to_owned(),
            trigger_kind: trigger_kind.to_owned(),
            timezone_name: "Asia/Hong_Kong".to_owned(),
            window_start_unix_ms,
            window_end_exclusive_unix_ms,
            graph_id: "history-maintenance-graph".to_owned(),
            graph_hash: hash(500),
            binding_version: 1,
            prompt_bundle_hash: hash(501),
            output_contract_version: 1,
            route: json!({"channel_id": "test", "model_id": "test", "generation": 1}),
            source_selection,
            supersession_kind: None,
            supersedes_run_id: None,
            source_fingerprint_sha256: None,
            now_unix_ms,
        })
        .unwrap_or_else(|error| panic!("claim test run {run_id} ({task_kind:?}): {error:?}"))
        .run
        .run_id
}

fn daily_event_window(period_key: &str) -> (u64, u64) {
    let date = NaiveDate::parse_from_str(period_key, "%Y-%m-%d").expect("daily period date");
    let next_date = date
        .checked_add_days(Days::new(1))
        .expect("next daily period date");
    let start = Hong_Kong
        .from_local_datetime(&date.and_hms_opt(0, 0, 0).expect("midnight"))
        .single()
        .expect("unambiguous daily period start");
    let end = Hong_Kong
        .from_local_datetime(&next_date.and_hms_opt(0, 0, 0).expect("next midnight"))
        .single()
        .expect("unambiguous daily period end");
    (
        start.timestamp_millis() as u64,
        end.timestamp_millis() as u64,
    )
}

fn verified_reauth(
    request: &FormalMemoryMaintenanceRequest,
) -> VerifiedFormalMemoryMaintenanceReauth {
    let candidate_sha256 =
        formal_memory_maintenance_candidate_sha256(request).expect("candidate hash");
    VerifiedFormalMemoryMaintenanceReauth {
        receipt_id: format!("reauth_{}", &candidate_sha256[..24]),
        actor_person_id: request.actor_person_id.clone(),
        proposal_id: format!("memmaint:{}", &candidate_sha256[..32]),
        candidate_sha256,
        purpose: "memory_privileged_maintain".to_owned(),
        decision: "yes".to_owned(),
        credential_revision: 1,
        issued_at_unix_ms: request.now_unix_ms,
        expires_at_unix_ms: request.now_unix_ms + 300_000,
        authentication_source: Default::default(),
    }
}

fn advance_memory_revision(store: &PostgresXingshiFormalStore, memory_id: &str, now_unix_ms: u64) {
    let current = store
        .formal_memory_maintenance_target(WORKSPACE_ID, memory_id)
        .expect("current formal memory target");
    let request = FormalMemoryMaintenanceRequest {
        workspace_id: WORKSPACE_ID.to_owned(),
        canonical_memory_id: memory_id.to_owned(),
        expected_revision: current.revision,
        action: FormalMemoryMaintenanceAction::Update,
        zones: Some(current.zones),
        reason: "acceptance history revision".to_owned(),
        actor_person_id: ACTOR_PERSON_ID.to_owned(),
        now_unix_ms,
    };
    store
        .maintain_formal_memory(&request, &verified_reauth(&request))
        .expect("advance formal memory revision");
}

fn event_request(
    action: &str,
    record_id: Option<&str>,
    expected_revision: Option<u64>,
    payload: Option<Value>,
) -> BusinessMutationRequest {
    BusinessMutationRequest {
        dataset: "event_records".to_owned(),
        action: action.to_owned(),
        record_id: record_id.map(str::to_owned),
        person_id: None,
        expected_revision,
        expected_modified_at_unix_ms: None,
        payload,
        reason: "history maintenance acceptance".to_owned(),
        source_refs: vec!["history-maintenance-source".to_owned()],
    }
}

fn event_payload(summary: &str) -> Value {
    json!({
        "summary": summary,
        "notes": "historical receipt body",
        "score": 50,
        "occurred_week": "2026-W34"
    })
}

fn insert_consumption(
    inspect: &mut postgres::Client,
    run_id: &str,
    task_kind: &str,
    period_key: &str,
    organizer_input_seq: i64,
    now_unix_ms: u64,
) {
    inspect
        .execute(
            "UPDATE yichen_xingshi.formal_runs
             SET status = 'completed', updated_at_unix_ms = $2
             WHERE run_id = $1",
            &[&run_id, &(now_unix_ms as i64)],
        )
        .expect("complete fixture source run");
    inspect
        .execute(
            "INSERT INTO yichen_xingshi.formal_run_source_activations
                (run_id, workspace_id, task_kind, period_key, status, manifest_sha256,
                 m01_cutoff_seq, organizer_input_cutoff_seq, activated_at_unix_ms)
             VALUES ($1, $2, $3, $4, 'completed', $5, 2, $6, $7)",
            &[
                &run_id,
                &WORKSPACE_ID,
                &task_kind,
                &period_key,
                &hash(700),
                &organizer_input_seq,
                &(now_unix_ms as i64),
            ],
        )
        .expect("activate fixture source run");
    inspect
        .execute(
            "INSERT INTO yichen_xingshi.formal_run_input_consumptions
                (workspace_id, period_kind, organizer_input_seq, run_id, disposition,
                 consumed_at_unix_ms)
             VALUES ($1, $2, $3, $4, 'consumed', $5)",
            &[
                &WORKSPACE_ID,
                &task_kind,
                &organizer_input_seq,
                &run_id,
                &(now_unix_ms as i64),
            ],
        )
        .expect("consume fixture source input");
}

fn seed_ledger(
    inspect: &mut postgres::Client,
    run_id: &str,
    revision_id: &str,
    status: &str,
    created_at_unix_ms: u64,
) {
    let step_id = format!("ledger-step-{revision_id}");
    let commit_id = format!("ledger-commit-{revision_id}");
    inspect
        .execute(
            "UPDATE yichen_xingshi.formal_runs
             SET status = $2,
                 updated_at_unix_ms = GREATEST(updated_at_unix_ms, $3)
             WHERE run_id = $1",
            &[&run_id, &status, &(created_at_unix_ms as i64)],
        )
        .expect("set ledger run status");
    inspect
        .execute(
            "INSERT INTO yichen_xingshi.formal_steps
                (run_id, step_id, step_kind, status, attempt, input_sha256, output_sha256,
                 input_artifact_refs_json, started_at_unix_ms, finished_at_unix_ms)
             VALUES ($1, $2, 'contribution_commit', 'completed', 1, $3, $3, '[]'::jsonb,
                     $4, $4)",
            &[&run_id, &step_id, &hash(800), &(created_at_unix_ms as i64)],
        )
        .expect("insert ledger source step");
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
                &hash(800),
                &(created_at_unix_ms as i64),
            ],
        )
        .expect("insert ledger commit receipt");
    inspect
        .execute(
            "INSERT INTO yichen_xingshi.cognition_revision_ledger
                (workspace_id, revision_id, new_cognition_id, new_cognition_payload_json,
                 all_old_refs_json, model_judgment, model_reasoning, operations_json,
                 origin_run_id, origin_step_id, origin_item_index, commit_id,
                 created_at_unix_ms)
             VALUES ($1, $2, NULL, NULL, '[]'::jsonb, 'historical judgment',
                     'historical reasoning', '[]'::jsonb, $3, $4, 0, $5, $6)",
            &[
                &WORKSPACE_ID,
                &revision_id,
                &run_id,
                &step_id,
                &commit_id,
                &(created_at_unix_ms as i64),
            ],
        )
        .expect("insert ledger history");
}

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME and creates an isolated temporary PostgreSQL cluster"]
fn history_maintenance_prunes_only_terminal_consumed_bodies_and_serializes_source_freeze() {
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME")
            .expect("YICHEN_POSTGRES_RUNTIME is required for this opt-in acceptance test"),
    )
    .canonicalize()
    .expect("PostgreSQL runtime path");
    let root = std::env::temp_dir().join(format!(
        "yichen-history-maintenance-{}-{}",
        std::process::id(),
        TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).expect("temporary acceptance root");
    let root = root.canonicalize().expect("canonical acceptance root");
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("d".repeat(64)).expect("credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("initialize isolated cluster");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start isolated cluster");
    let catalog = manager.database_catalog().expect("catalog");
    let key = WorkspaceDatabaseKey::new("d".repeat(32)).expect("database key");
    let target = DatabaseTarget::workspace(&key);
    catalog.ensure_workspace_database(&key).expect("database");
    catalog.apply_migrations(&target, &yichen_jobs::job_migration_set().expect("job migrations"))
        .expect("apply the queue contract used by the manual claim guard");
    catalog
        .apply_migrations(
            &target,
            &xingshi_formal_migration_set().expect("formal migrations"),
        )
        .expect("apply formal migrations");

    let store = PostgresXingshiFormalStore::new(catalog.connect(&target).expect("store"));
    let source_service =
        PostgresHostBusinessBundleService::new(catalog.connect(&target).expect("source service"));
    let mut inspect = catalog.connect(&target).expect("inspect");
    let old_at = 1_800_000_000_000_u64;
    let initial_revision = old_at as i64;
    let now = old_at + (8 * 24 * 60 * 60 * 1_000);
    store
        .upsert_settings(yichen_xingshi_runtime::UpsertFormalSettingsRequest {
            workspace_id: WORKSPACE_ID.to_owned(),
            enabled: false,
            timezone_name: "Asia/Hong_Kong".to_owned(),
            binding_profile_id: XINGSHI_FORMAL_BINDING_PROFILE_ID.to_owned(),
            expected_revision: None,
            now_unix_ms: old_at,
        })
        .expect("formal settings");
    store
        .acquire_organizer_write_lease(OrganizerWriteLeaseRequest {
            workspace_id: WORKSPACE_ID.to_owned(),
            lease_id: "history-ingest".to_owned(),
            holder_id: "history-acceptance".to_owned(),
            scope: OrganizerWriteScope::FormalMemory,
            lease_duration_ms: 30_000,
            now_unix_ms: old_at,
        })
        .expect("acquire ingest lease")
        .expect("available ingest lease");
    let mut earliest = m01_entry(1, "safe");
    // The old ledger periods below belong to a workspace that already had memory.
    earliest.inline_snapshot["received_at"] = json!("2026-07-20T08:00:00+08:00");
    let ingest = store
        .ingest_formal_memory_page(FormalMemoryM01PageRequest {
            workspace_id: WORKSPACE_ID.to_owned(),
            write_lease_id: "history-ingest".to_owned(),
            source_cursor: 0,
            next_source_cursor: 2,
            source_high_watermark: 2,
            entries: vec![earliest, m01_entry(2, "failed-frozen")],
            ingested_at_unix_ms: old_at,
        })
        .expect("ingest formal memories");
    store
        .release_organizer_write_lease(ReleaseOrganizerWriteLeaseRequest {
            workspace_id: WORKSPACE_ID.to_owned(),
            lease_id: "history-ingest".to_owned(),
            holder_id: "history-acceptance".to_owned(),
            released_at_unix_ms: old_at + 1,
        })
        .expect("release ingest lease");
    let safe_memory_id = ingest.canonical_memory_ids[0].clone();
    let failed_memory_id = ingest.canonical_memory_ids[1].clone();

    // The source-freeze thread cannot start a repeatable-read snapshot until
    // the same organizer lock held by the simulated maintenance transaction
    // is released. Its manifest captures only the later failed input.
    let failed_run_id = claim_run(
        &store,
        "history-failed-freeze",
        FormalTaskKind::DailyEvent,
        "2026-08-20",
        now,
        Some(FormalSourceSelection {
            start_at: None,
            end_before: None,
            source_ids: vec![failed_memory_id.clone()],
        }),
    );
    let mut lock_transaction = inspect.transaction().expect("organizer lock transaction");
    lock_transaction
        .query_one(
            "SELECT pg_advisory_xact_lock(hashtextextended($1::text, 0))",
            &[&format!("xingshi-organizer:{WORKSPACE_ID}")],
        )
        .expect("acquire organizer lock");
    let (freeze_sender, freeze_receiver) = mpsc::channel();
    let freeze_run_id = failed_run_id.clone();
    let freeze_thread = thread::spawn(move || {
        let result = source_service.freeze_formal_memory_source_bundle(&freeze_run_id);
        freeze_sender.send(result).expect("return freeze result");
    });
    thread::sleep(Duration::from_millis(100));
    assert!(
        freeze_receiver.try_recv().is_err(),
        "freeze must wait on the organizer lock before it reads a snapshot"
    );
    assert_eq!(
        lock_transaction
            .query_one(
                "SELECT count(*) FROM yichen_xingshi.formal_run_input_manifests WHERE run_id = $1",
                &[&failed_run_id],
            )
            .expect("manifest count while lock held")
            .get::<_, i64>(0),
        0
    );
    lock_transaction.commit().expect("release organizer lock");
    let failed_bundle = freeze_receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("freeze result after lock release")
        .expect("freeze formal memory source");
    freeze_thread.join().expect("freeze thread join");
    assert_eq!(failed_bundle.organizer_input_manifest.members.len(), 1);
    inspect
        .execute(
            "UPDATE yichen_xingshi.formal_runs SET status = 'failed' WHERE run_id = $1",
            &[&failed_run_id],
        )
        .expect("mark frozen run failed");

    advance_memory_revision(&store, &safe_memory_id, now);
    advance_memory_revision(&store, &failed_memory_id, now);
    let safe_input_seq = inspect
        .query_one(
            "SELECT organizer_input_seq
             FROM yichen_xingshi.formal_memory_organizer_inputs
             WHERE workspace_id = $1 AND canonical_memory_id = $2 AND input_revision = $3",
            &[&WORKSPACE_ID, &safe_memory_id, &initial_revision],
        )
        .expect("safe old input sequence")
        .get::<_, i64>(0);
    let failed_input_seq = inspect
        .query_one(
            "SELECT organizer_input_seq
             FROM yichen_xingshi.formal_memory_organizer_inputs
             WHERE workspace_id = $1 AND canonical_memory_id = $2 AND input_revision = $3",
            &[&WORKSPACE_ID, &failed_memory_id, &initial_revision],
        )
        .expect("failed old input sequence")
        .get::<_, i64>(0);
    for (run_id, task_kind, period_key, formal_kind) in [
        (
            "history-consume-event",
            "daily_event",
            "2026-08-21",
            FormalTaskKind::DailyEvent,
        ),
        (
            "history-consume-cognition",
            "daily_cognition_and_temporary_knowledge",
            "2026-08-22",
            FormalTaskKind::DailyCognitionAndTemporaryKnowledge,
        ),
        (
            "history-consume-relationship",
            "daily_relationship_and_organization",
            "2026-08-23",
            FormalTaskKind::DailyRelationshipAndOrganization,
        ),
        (
            "history-consume-weekly",
            "weekly_journal",
            "2026-W34",
            FormalTaskKind::WeeklyJournal,
        ),
    ] {
        let run_id = claim_run(&store, run_id, formal_kind, period_key, now, None);
        insert_consumption(
            &mut inspect,
            &run_id,
            task_kind,
            period_key,
            safe_input_seq,
            now,
        );
    }
    // The failed frozen input satisfies every normal route-consumption
    // condition too. Its unfinished manifest is therefore the sole reason it
    // remains available for repair below.
    for (run_id, task_kind, period_key, formal_kind) in [
        (
            "history-failed-consume-event",
            "daily_event",
            "2026-08-24",
            FormalTaskKind::DailyEvent,
        ),
        (
            "history-failed-consume-cognition",
            "daily_cognition_and_temporary_knowledge",
            "2026-08-25",
            FormalTaskKind::DailyCognitionAndTemporaryKnowledge,
        ),
        (
            "history-failed-consume-relationship",
            "daily_relationship_and_organization",
            "2026-08-26",
            FormalTaskKind::DailyRelationshipAndOrganization,
        ),
        (
            "history-failed-consume-weekly",
            "weekly_journal",
            "2026-W35",
            FormalTaskKind::WeeklyJournal,
        ),
    ] {
        let run_id = claim_run(&store, run_id, formal_kind, period_key, now, None);
        insert_consumption(
            &mut inspect,
            &run_id,
            task_kind,
            period_key,
            failed_input_seq,
            now,
        );
    }

    let completed_ledger_run = claim_run(
        &store,
        "history-ledger-completed",
        FormalTaskKind::WeeklyJournal,
        "2026-W33",
        now,
        None,
    );
    let failed_ledger_run = claim_run(
        &store,
        "history-ledger-failed",
        FormalTaskKind::WeeklyJournal,
        "2026-W32",
        now,
        None,
    );
    let cancelled_ledger_run = claim_run(
        &store,
        "history-ledger-cancelled",
        FormalTaskKind::WeeklyJournal,
        "2026-W31",
        now,
        None,
    );
    seed_ledger(
        &mut inspect,
        &completed_ledger_run,
        "history-ledger-completed",
        "completed",
        old_at,
    );
    seed_ledger(
        &mut inspect,
        &failed_ledger_run,
        "history-ledger-failed",
        "failed",
        old_at,
    );
    seed_ledger(
        &mut inspect,
        &cancelled_ledger_run,
        "history-ledger-cancelled",
        "cancelled",
        old_at,
    );

    let created = store
        .mutate_business(
            WORKSPACE_ID,
            "history-event-create",
            &event_request("create", None, None, Some(event_payload("created event"))),
        )
        .expect("create direct event");
    let update_request = event_request(
        "update",
        Some(&created.record_id),
        created.revision,
        Some(event_payload("updated event")),
    );
    let updated = store
        .mutate_business(WORKSPACE_ID, "history-event-update", &update_request)
        .expect("update direct event");
    inspect
        .execute(
            "UPDATE yichen_xingshi.business_mutation_receipts
             SET created_at_unix_ms = $2
             WHERE workspace_id = $1
               AND mutation_id IN ('history-event-create', 'history-event-update')",
            &[&WORKSPACE_ID, &(old_at as i64)],
        )
        .expect("age direct receipts");

    // Copy only synthetic rows. Keep them young through the original tests so
    // they also prove the batch limit is applied after eligibility filtering.
    inspect
        .execute(
            "INSERT INTO yichen_xingshi.cognition_revision_ledger
            (workspace_id, revision_id, all_old_refs_json, model_judgment, operations_json,
             origin_run_id, origin_step_id, origin_item_index, commit_id, created_at_unix_ms)
         SELECT workspace_id, 'batch-ledger-' || n, all_old_refs_json, model_judgment,
                operations_json, origin_run_id, origin_step_id, n, commit_id, $2
         FROM yichen_xingshi.cognition_revision_ledger CROSS JOIN generate_series(1, 521) n
         WHERE workspace_id = $1 AND revision_id = 'history-ledger-completed'",
            &[&WORKSPACE_ID, &(now as i64)],
        )
        .expect("seed same-timestamp ledger backlog");
    inspect.execute(
        "INSERT INTO yichen_xingshi.business_mutation_receipts
            (workspace_id, mutation_id, request_sha256, dataset, action, record_id, disposition,
             before_revision, result_revision, request_json, before_row_json, result_json, created_at_unix_ms)
         SELECT workspace_id, 'batch-mutation-' || n, request_sha256, dataset, action, record_id,
                disposition, before_revision, result_revision, request_json, before_row_json, result_json, $2
         FROM yichen_xingshi.business_mutation_receipts CROSS JOIN generate_series(1, 521) n
         WHERE workspace_id = $1 AND mutation_id = 'history-event-update'",
        &[&WORKSPACE_ID, &(now as i64)],
    ).expect("seed same-timestamp receipt backlog");

    let result: XingshiHistoryMaintenanceResult = store
        .maintain_expired_history(WORKSPACE_ID, now)
        .expect("history maintenance");
    assert_eq!(result.cognition_revision_ledgers_deleted, 2);
    assert_eq!(result.business_mutation_receipts_pruned, 2);
    assert_eq!(result.formal_memory_revisions_deleted, 1);
    assert_eq!(result.formal_memory_inputs_deleted, 1);
    assert_eq!(
        inspect
            .query_one(
                "SELECT count(*) FROM yichen_xingshi.cognition_revision_ledger
                 WHERE workspace_id = $1 AND revision_id = 'history-ledger-completed'",
                &[&WORKSPACE_ID],
            )
            .expect("completed ledger count")
            .get::<_, i64>(0),
        0
    );
    assert_eq!(
        inspect
            .query_one(
                "SELECT count(*) FROM yichen_xingshi.cognition_revision_ledger
                 WHERE workspace_id = $1 AND revision_id = 'history-ledger-failed'",
                &[&WORKSPACE_ID],
            )
            .expect("failed ledger count")
            .get::<_, i64>(0),
        1
    );
    assert_eq!(
        inspect
            .query_one(
                "SELECT count(*) FROM yichen_xingshi.cognition_revision_ledger
                 WHERE workspace_id = $1 AND revision_id = 'history-ledger-cancelled'",
                &[&WORKSPACE_ID],
            )
            .expect("cancelled ledger count")
            .get::<_, i64>(0),
        0
    );
    assert_eq!(
        inspect
            .query_one(
                "SELECT count(*) FROM yichen_xingshi.formal_memory_revisions
                 WHERE workspace_id = $1 AND canonical_memory_id = $2 AND revision = $3",
                &[&WORKSPACE_ID, &safe_memory_id, &initial_revision],
            )
            .expect("safe old revision removed")
            .get::<_, i64>(0),
        0
    );
    assert_eq!(
        inspect
            .query_one(
                "SELECT count(*) FROM yichen_xingshi.formal_memory_organizer_inputs
                 WHERE workspace_id = $1 AND canonical_memory_id = $2 AND input_revision = $3",
                &[&WORKSPACE_ID, &safe_memory_id, &initial_revision],
            )
            .expect("safe old input removed")
            .get::<_, i64>(0),
        0
    );
    assert_eq!(
        inspect
            .query_one(
                "SELECT count(*) FROM yichen_xingshi.formal_memory_revisions
                 WHERE workspace_id = $1 AND canonical_memory_id = $2 AND revision = $3",
                &[&WORKSPACE_ID, &failed_memory_id, &initial_revision],
            )
            .expect("failed frozen revision retained")
            .get::<_, i64>(0),
        1
    );
    assert_eq!(
        store
            .formal_memory_maintenance_target(WORKSPACE_ID, &safe_memory_id)
            .expect("current formal memory remains readable")
            .revision,
        now
    );
    assert_eq!(
        store
            .mutate_business(WORKSPACE_ID, "history-event-update", &update_request)
            .expect("pruned receipt replays idempotently"),
        updated
    );
    let repeated = store
        .maintain_expired_history(WORKSPACE_ID, now + 1)
        .expect("repeat history maintenance");
    assert_eq!(
        (
            repeated.cognition_revision_ledgers_deleted,
            repeated.business_mutation_receipts_pruned,
            repeated.formal_memory_revisions_deleted,
            repeated.formal_memory_inputs_deleted,
        ),
        (0, 0, 0, 0),
        "a clean pass must not create redundant backup mutations"
    );
    for (table_name, operation) in [
        ("cognition_revision_ledger", "delete"),
        ("business_mutation_receipts", "update"),
        ("formal_memory_revisions", "delete"),
        ("formal_memory_organizer_inputs", "delete"),
    ] {
        assert!(
            inspect
                .query_one(
                    "SELECT EXISTS(
                        SELECT 1 FROM yichen_xingshi.backup_change_ledger
                        WHERE workspace_id = $1 AND table_name = $2 AND operation = $3
                    )",
                    &[&WORKSPACE_ID, &table_name, &operation],
                )
                .expect("backup change lookup")
                .get::<_, bool>(0),
            "retention change for {table_name} must stay in the existing incremental backup ledger"
        );
    }

    inspect
        .execute(
            "UPDATE yichen_xingshi.cognition_revision_ledger SET created_at_unix_ms = $2
         WHERE workspace_id = $1 AND revision_id LIKE 'batch-ledger-%'",
            &[&WORKSPACE_ID, &(old_at as i64)],
        )
        .unwrap();
    inspect
        .execute(
            "UPDATE yichen_xingshi.business_mutation_receipts SET created_at_unix_ms = $2
         WHERE workspace_id = $1 AND mutation_id LIKE 'batch-mutation-%'",
            &[&WORKSPACE_ID, &(old_at as i64)],
        )
        .unwrap();
    let mut held = inspect.transaction().unwrap();
    held.query_one(
        "SELECT pg_advisory_xact_lock(hashtextextended($1::text, 0))",
        &[&format!("xingshi-organizer:{WORKSPACE_ID}")],
    )
    .unwrap();
    let contended = thread::scope(|scope| {
        let (signal, wait) = mpsc::channel();
        let store = &store;
        let attempt = scope.spawn(move || {
            let outcome = store.maintain_expired_history(WORKSPACE_ID, now + 2);
            let _ = signal.send(());
            outcome
        });
        let bounded = wait.recv_timeout(Duration::from_millis(1600)).is_ok();
        held.rollback().unwrap();
        (bounded, attempt.join().unwrap().is_err())
    });
    let mut counts = Vec::new();
    for tick in 3..=5 {
        let result = store
            .maintain_expired_history(WORKSPACE_ID, now + tick)
            .unwrap();
        counts.push((
            result.cognition_revision_ledgers_deleted,
            result.business_mutation_receipts_pruned,
            result.may_have_more(),
        ));
    }
    // This separate business request uses the real database clock, not the
    // synthetic history clock. Do not mix it into the 521-row fixture.
    store
        .mutate_business(
            WORKSPACE_ID,
            "history-event-delete",
            &event_request("delete", Some(&created.record_id), updated.revision, None),
        )
        .expect("create receipt remains a direct-delete guard after pruning");
    drop(store);
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("stop cluster");
    let _ = fs::remove_dir_all(&root);
    assert_eq!(
        (contended, counts),
        (
            (true, true),
            vec![(512, 512, true), (9, 9, false), (0, 0, false)]
        )
    );
}
