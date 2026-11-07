use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{Datelike, NaiveDate, TimeZone};
use chrono_tz::Tz;
use serde_json::json;
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_xingshi_runtime::{
    BarrierStatus, BindFormalSourceRequest, ClaimPeriodRequest, FinishStepRequest,
    FormalBarrierKind, FormalMemoryBundleReceipt, FormalRunStatus, FormalSourceBindingReceipt,
    FormalStepKind, FormalStepStatus, FormalTaskKind, PostgresHostBusinessBundleService,
    PostgresXingshiFormalStore, ProposalEnvelope, RecordBarrierRequest, StagedProposalNode,
    StartStepRequest, XINGSHI_FORMAL_BINDING_PROFILE_ID, restricted_reading_view_receipt_sha256,
    sidecar_manifest_receipt_sha256, staged_proposal_aggregate_sha256, validate_proposal_envelope,
};
use yichen_xingshi_runtime::{
    MAX_FORMAL_FRAGMENT_BYTES, P0_READING_VIEW_POLICY_ID, RestrictedReadingViewReceipt,
    SidecarManifestReceipt,
};

static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);

const TASK_KIND: FormalTaskKind = FormalTaskKind::DailyRelationshipAndOrganization;
const PERIOD_KEY: &str = "2026-09-03";
const WORKSPACE_ID: &str = "workspace-formal-relationship-commit";
const SOURCE_REF: &str = "source-relationship";
const SOURCE_MANIFEST_SHA256: &str =
    "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

fn daily_window() -> (u64, u64) {
    let timezone: Tz = "Asia/Hong_Kong".parse().expect("timezone");
    let day = NaiveDate::parse_from_str(PERIOD_KEY, "%Y-%m-%d").expect("period");
    let start = timezone
        .from_local_datetime(&day.and_hms_opt(0, 0, 0).expect("start"))
        .single()
        .expect("single start")
        .timestamp_millis() as u64;
    let end = timezone
        .from_local_datetime(
            &day.succ_opt()
                .expect("next day")
                .and_hms_opt(0, 0, 0)
                .expect("end"),
        )
        .single()
        .expect("single end")
        .timestamp_millis() as u64;
    (start, end)
}

fn sidecar_manifest(bundle: &FormalMemoryBundleReceipt) -> SidecarManifestReceipt {
    let manifest_ref = "manifest-relationship".to_owned();
    let manifest_sha256 =
        "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd".to_owned();
    let mut reading_view = RestrictedReadingViewReceipt {
        schema_version: 2,
        projection_policy_id: P0_READING_VIEW_POLICY_ID.to_owned(),
        input_ref: manifest_ref.clone(),
        input_sha256: manifest_sha256.clone(),
        projection_ref: "projection-relationship".to_owned(),
        projection_sha256: SOURCE_MANIFEST_SHA256.to_owned(),
        fragment_max_bytes: MAX_FORMAL_FRAGMENT_BYTES,
        batches: Vec::new(),
        allowed_source_refs: vec![SOURCE_REF.to_owned()],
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
    reading_view.receipt_sha256 =
        restricted_reading_view_receipt_sha256(&reading_view).expect("reading view hash");
    let mut receipt = SidecarManifestReceipt {
        schema_version: 1,
        run_id: bundle.run_id.clone(),
        period_key: bundle.period_key.clone(),
        source_fingerprint_sha256: bundle.source_fingerprint_sha256.clone(),
        target_journal_binding: bundle.target_journal_binding.clone(),
        manifest_ref,
        manifest_sha256,
        reading_view,
        receipt_sha256: String::new(),
    };
    receipt.receipt_sha256 = sidecar_manifest_receipt_sha256(&receipt).expect("manifest hash");
    receipt
}

fn complete_step(
    store: &PostgresXingshiFormalStore,
    run_id: &str,
    step_id: &str,
    step_kind: FormalStepKind,
    input_sha256: &str,
    output_sha256: &str,
    now: u64,
) {
    store
        .start_step(StartStepRequest {
            run_id: run_id.to_owned(),
            step_id: step_id.to_owned(),
            step_kind,
            attempt: 1,
            input_sha256: input_sha256.to_owned(),
            input_artifact_refs: Vec::new(),
            now_unix_ms: now,
        })
        .expect("start formal step");
    store
        .finish_step(FinishStepRequest {
            run_id: run_id.to_owned(),
            step_id: step_id.to_owned(),
            attempt: 1,
            input_sha256: input_sha256.to_owned(),
            status: FormalStepStatus::Completed,
            output_sha256: Some(output_sha256.to_owned()),
            output_artifact_ref: Some(format!("{step_id}-output")),
            beichen_run_id: Some("beichen-formal-relationship-test".to_owned()),
            error_code: None,
            now_unix_ms: now + 1,
        })
        .expect("finish formal step");
}

fn record_satisfied_barrier(
    store: &PostgresXingshiFormalStore,
    run_id: &str,
    barrier_id: &str,
    barrier_kind: FormalBarrierKind,
    now: u64,
) {
    store
        .record_barrier(RecordBarrierRequest {
            run_id: run_id.to_owned(),
            barrier_id: barrier_id.to_owned(),
            barrier_kind,
            status: BarrierStatus::Satisfied,
            evidence: json!({"acceptance": barrier_kind}),
            now_unix_ms: now,
        })
        .expect("record formal barrier");
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn formal_relationship_commit_writes_new_person_before_membership() {
    run_relationship_commit_scenario(None);
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn formal_relationship_commit_rejects_native_channel_detachment_atomically() {
    for with_ordinary_channel in [false, true] {
        run_relationship_commit_scenario(Some(with_ordinary_channel));
    }
}

fn run_relationship_commit_scenario(native_with_ordinary_channel: Option<bool>) {
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME")
            .expect("YICHEN_POSTGRES_RUNTIME is required for this opt-in acceptance test"),
    )
    .canonicalize()
    .expect("PostgreSQL runtime path");
    let root = std::env::temp_dir().join(format!(
        "yichen-formal-relationship-commit-{}-{}",
        std::process::id(),
        TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).expect("temporary acceptance root");
    let root = root.canonicalize().expect("canonical acceptance root");
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("f".repeat(64)).expect("credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("initialize cluster");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start isolated cluster");
    let catalog = manager.database_catalog().expect("catalog");
    let key = WorkspaceDatabaseKey::new("f".repeat(32)).expect("database key");
    let target = DatabaseTarget::workspace(&key);
    catalog.ensure_workspace_database(&key).expect("database");
    catalog
        .apply_migrations(
            &target,
            &yichen_jobs::job_migration_set().expect("jobs migration set"),
        )
        .expect("install the real queue required by manual claim admission");
    catalog
        .apply_migrations(
            &target,
            &yichen_xingshi_runtime::xingshi_formal_migration_set().expect("formal migrations"),
        )
        .expect("apply formal migrations");

    let mut inspect = catalog.connect(&target).expect("inspect");
    inspect.execute(
        "INSERT INTO yichen_xingshi.relationship_person_identity_registry
         (workspace_id, person_id, identity_kind, lifecycle_status, created_at_unix_ms)
         VALUES ($1, 'PID_SAVED_RELATIVE', 'current', 'active', 1)",
        &[&WORKSPACE_ID],
    ).expect("seed saved person identity");
    inspect.execute(
        "INSERT INTO yichen_xingshi.relationship_records
         (workspace_id, record_id, person_id, occurred_week, source_refs_json,
          revision, created_at_unix_ms, updated_at_unix_ms,
          objective_identity_attributes_json, channel_identity_index_json,
          objective_relationships_json, subjective_relationships_json,
          subjective_affinity, knowledge_and_experiences_json, long_term_summary,
          creation_provenance_kind, creation_bootstrap_ref)
         VALUES ($1, 'PID_SAVED_RELATIVE', 'PID_SAVED_RELATIVE', '2026-W36', '[]'::jsonb,
                 7, 1, 1, '{\"kinship\":\"relative\"}'::jsonb,
                 '{\"saved-account\":\"90001\"}'::jsonb, '[]'::jsonb, '[]'::jsonb,
                 0, '[]'::jsonb, 'A saved relative.', 'system_bootstrap', repeat('1',64))",
        &[&WORKSPACE_ID],
    ).expect("seed saved person with one channel");
    inspect.execute(
        "INSERT INTO yichen_xingshi.relationship_account_bindings
         (workspace_id, account_key, account_value, record_id, person_id,
          created_at_unix_ms, updated_at_unix_ms)
         VALUES ($1, 'saved-account', '90001', 'PID_SAVED_RELATIVE', 'PID_SAVED_RELATIVE', 1, 1)",
        &[&WORKSPACE_ID],
    ).expect("seed exact saved channel binding");
    let native_identity = "a".repeat(64);
    let native_key = yichen_xingshi_runtime::runtime_identity_account_key(
        "yichen_native", "beichen-global", &native_identity,
    ).expect("canonical native account key");
    let mut native_channels = std::collections::BTreeMap::from([(native_key.clone(), native_identity.clone())]);
    if let Some(with_ordinary_channel) = native_with_ordinary_channel {
        if with_ordinary_channel {
            native_channels.insert("native-ordinary-account".to_owned(), "10002".to_owned());
        }
        inspect.execute(
            "INSERT INTO yichen_xingshi.relationship_person_identity_registry
             (workspace_id, person_id, identity_kind, lifecycle_status, created_at_unix_ms)
             VALUES ($1, 'PID_NATIVE_BOUND', 'current', 'active', 1)",
            &[&WORKSPACE_ID],
        ).expect("seed native person identity");
        inspect.execute(
            "INSERT INTO yichen_xingshi.relationship_records
             (workspace_id, record_id, person_id, occurred_week, source_refs_json,
              revision, created_at_unix_ms, updated_at_unix_ms,
              objective_identity_attributes_json, channel_identity_index_json,
              objective_relationships_json, subjective_relationships_json,
              subjective_affinity, knowledge_and_experiences_json, long_term_summary,
              creation_provenance_kind, creation_bootstrap_ref)
             VALUES ($1, 'PID_NATIVE_BOUND', 'PID_NATIVE_BOUND', '2026-W36', '[]'::jsonb,
                     9, 1, 1, '{}'::jsonb, $2, '[]'::jsonb, '[]'::jsonb, 0, '[]'::jsonb,
                     'Native identity fixture.', 'system_bootstrap', repeat('2',64))",
            &[&WORKSPACE_ID, &serde_json::to_value(&native_channels).expect("native channels")],
        ).expect("seed canonical native person");
        for (key, value) in &native_channels {
            inspect.execute(
                "INSERT INTO yichen_xingshi.relationship_account_bindings
                 (workspace_id, account_key, account_value, record_id, person_id,
                  created_at_unix_ms, updated_at_unix_ms)
                 VALUES ($1, $2, $3, 'PID_NATIVE_BOUND', 'PID_NATIVE_BOUND', 1, 1)",
                &[&WORKSPACE_ID, key, value],
            ).expect("seed canonical native binding");
        }
    }
    let store = PostgresXingshiFormalStore::new(catalog.connect(&target).expect("store"));
    store
        .upsert_settings(yichen_xingshi_runtime::UpsertFormalSettingsRequest {
            workspace_id: WORKSPACE_ID.to_owned(),
            enabled: true,
            timezone_name: "Asia/Hong_Kong".to_owned(),
            binding_profile_id: XINGSHI_FORMAL_BINDING_PROFILE_ID.to_owned(),
            expected_revision: None,
            now_unix_ms: 1_800_000_000_000,
        })
        .expect("formal settings");
    let (window_start, window_end) = daily_window();
    let run = store
        .claim_period(ClaimPeriodRequest {
            run_id: "formal-relationship-commit-run".to_owned(),
            job_id: "formal-relationship-commit-job".to_owned(),
            workspace_id: WORKSPACE_ID.to_owned(),
            task_kind: TASK_KIND,
            period_key: PERIOD_KEY.to_owned(),
            trigger_kind: "manual".to_owned(),
            timezone_name: "Asia/Hong_Kong".to_owned(),
            window_start_unix_ms: window_start,
            window_end_exclusive_unix_ms: window_end,
            graph_id: "formal-relationship-commit-test".to_owned(),
            graph_hash: "a".repeat(64),
            binding_version: 1,
            prompt_bundle_hash: "b".repeat(64),
            output_contract_version: 1,
            route: json!({"channel_id":"test","model_id":"test","generation":1}),
            source_selection: None,
            supersession_kind: None,
            supersedes_run_id: None,
            source_fingerprint_sha256: None,
            now_unix_ms: 1_800_000_000_000,
        })
        .expect("claim formal period")
        .run;

    let source_service =
        PostgresHostBusinessBundleService::new(catalog.connect(&target).expect("source service"));
    let bundle = source_service
        .freeze_formal_memory_source_bundle(&run.run_id)
        .expect("freeze empty formal-memory source bundle");
    let manifest = sidecar_manifest(&bundle);
    let source = FormalSourceBindingReceipt::FormalMemoryBundle {
        bundle: Box::new(bundle),
        manifest: Box::new(manifest),
    };
    let run = store
        .bind_formal_source(BindFormalSourceRequest {
            run_id: run.run_id.clone(),
            expected_run_revision: run.revision,
            source,
            now_unix_ms: 1_800_000_000_100,
        })
        .expect("bind formal source");

    complete_step(
        &store,
        &run.run_id,
        "01-preflight",
        FormalStepKind::Preflight,
        "1".repeat(64).as_str(),
        "2".repeat(64).as_str(),
        1_800_000_000_200,
    );
    complete_step(
        &store,
        &run.run_id,
        "02-source-manifest",
        FormalStepKind::SourceManifest,
        SOURCE_MANIFEST_SHA256,
        "4".repeat(64).as_str(),
        1_800_000_000_300,
    );
    record_satisfied_barrier(
        &store,
        &run.run_id,
        "source-frozen",
        FormalBarrierKind::SourceFrozen,
        1_800_000_000_400,
    );
    let day = NaiveDate::parse_from_str(PERIOD_KEY, "%Y-%m-%d").expect("period");
    let iso_week = day.iso_week();
    let occurred_week = format!("{:04}-W{:02}", iso_week.year(), iso_week.week());
    let mut envelope: ProposalEnvelope = serde_json::from_value(json!({
        "schema_version": 1,
        "run_id": run.run_id.clone(),
        "step_id": "04-contribution-commit",
        "source_manifest_sha256": SOURCE_MANIFEST_SHA256,
        "proposal_mode": "task_bound_direct",
        "events": [],
        "cognitions": [],
        "cognition_revisions": [],
        "relationships": [{
            "candidate_id": "candidate-new",
            "objective_identity_attributes": {"real_name": "Fixture Confirmed Human Name"},
            "channel_identity_index": {"qq-account": "10001"},
            "channel_identities": {"unclassified": {
                "account_ids": [{"account_id":"10001","account_key":"qq-account"}],
                "nicknames": ["New Person"]
            }},
            "objective_relationships": [],
            "subjective_relationships": [],
            "subjective_affinity": 0,
            "knowledge_and_experiences": [],
            "long_term_summary": "A newly recorded person.",
            "occurred_week": occurred_week,
            "source_refs": [SOURCE_REF]
        }],
        "temporary_knowledge": [],
        "organizations": [{
            "organization_id": "organization-new",
            "organization_kind": "company",
            "title": "Example Company",
            "source_refs": [SOURCE_REF]
        }],
        "organization_memberships": [{
            "organization_id": "organization-new",
            "operation": "upsert",
            "person_channel_identity": {"key": "qq-account", "value": "10001"},
            "relation_label": "member",
            "source_refs": [SOURCE_REF]
        }],
        "journals": [],
        "self_reflection": null
    }))
    .expect("relationship and membership envelope");
    for ordinal in 0..129 {
        envelope.relationships.push(serde_json::from_value(json!({
            "candidate_id": format!("candidate-relative-{ordinal}"),
            "objective_identity_attributes": {"kinship": "relative"},
            "channel_identity_index": {}, "objective_relationships": [],
            "subjective_relationships": [], "subjective_affinity": 0,
            "knowledge_and_experiences": [], "long_term_summary": "A relative without a channel.",
            "occurred_week": occurred_week,
        })).expect("channel-less relative"));
    }
    envelope.relationships[0].person_relationship_patches = Some((0..129).map(|ordinal| {
        serde_json::from_value(json!({
            "operation": "upsert", "target_candidate_id": format!("candidate-relative-{ordinal}"),
            "relation_labels": ["relative"],
        })).expect("directed task-local relationship")
    }).collect());
    envelope.relationships[1].person_relationship_patches = Some(vec![
        serde_json::from_value(json!({
            "operation": "upsert", "target_candidate_id": "candidate-relative-1",
            "relation_labels": ["relative"],
        })).expect("second subject edge after 129 first-subject patches"),
    ]);
    envelope.relationships.push(serde_json::from_value(json!({
        "person_id": "PID_SAVED_RELATIVE", "expected_revision": 7,
        "occurred_week": occurred_week, "temporary_notes": "Still the same person.",
        "channel_identity_patches": [{"operation": "remove", "channel_identity": {
            "key": "saved-account", "value": "90001",
        }}],
    })).expect("saved person last-channel removal"));
    if native_with_ordinary_channel.is_some() {
        envelope.relationships.push(serde_json::from_value(json!({
            "person_id": "PID_NATIVE_BOUND", "expected_revision": 9,
            "occurred_week": occurred_week, "temporary_notes": "Must never be applied.",
            "channel_identity_patches": [{"operation": "remove", "channel_identity": {
                "key": native_key, "value": native_identity,
            }}],
        })).expect("native removal is a syntactically valid patch, not an authorized mutation"));
    }
    for selector in [
        json!({"person_candidate_id": "candidate-relative-0"}),
        json!({"person_id": "PID_SAVED_RELATIVE"}),
    ] {
        let mut membership = json!({
            "organization_id": "organization-new", "operation": "upsert", "relation_label": "member",
        });
        membership.as_object_mut().unwrap().extend(selector.as_object().unwrap().clone());
        envelope.organization_memberships.push(serde_json::from_value(membership).expect("person membership selector"));
    }
    let mut invalid_identity = serde_json::to_value(&envelope).expect("proposal value");
    invalid_identity["relationships"][0]["objective_identity_attributes"] = json!({"account_id":"10001"});
    assert!(validate_proposal_envelope(serde_json::from_value(invalid_identity).unwrap()).is_err(),
        "machine account identity must not become an objective human attribute");
    let batch = validate_proposal_envelope(envelope).expect("validate proposal envelope");
    complete_step(
        &store,
        &run.run_id,
        "03-daily-relationship-and-organization",
        FormalStepKind::DailyRelationshipAndOrganization,
        SOURCE_MANIFEST_SHA256,
        "5".repeat(64).as_str(),
        1_800_000_000_500,
    );
    let node = StagedProposalNode {
        run_id: run.run_id.clone(),
        source_manifest_sha256: SOURCE_MANIFEST_SHA256.to_owned(),
        parent_step_id: "03-daily-relationship-and-organization".to_owned(),
        parent_output_sha256: "5".repeat(64),
        batches: vec![batch.clone()],
    };
    let aggregate_sha256 = staged_proposal_aggregate_sha256(std::slice::from_ref(&node))
        .expect("aggregate proposal hash");
    store
        .start_step(StartStepRequest {
            run_id: run.run_id.clone(),
            step_id: "04-contribution-commit".to_owned(),
            step_kind: FormalStepKind::ContributionCommit,
            attempt: 1,
            input_sha256: aggregate_sha256.clone(),
            input_artifact_refs: Vec::new(),
            now_unix_ms: 1_800_000_000_600,
        })
        .expect("start contribution commit");
    let commit = store
        .commit_staged_proposals(&[node], "04-contribution-commit", 1_800_000_000_700)
        .expect("stage relationship and membership commit");
    record_satisfied_barrier(
        &store,
        &run.run_id,
        "proposal-validated",
        FormalBarrierKind::ProposalValidated,
        1_800_000_000_800,
    );
    store
        .finish_step(FinishStepRequest {
            run_id: run.run_id.clone(),
            step_id: "04-contribution-commit".to_owned(),
            attempt: 1,
            input_sha256: aggregate_sha256,
            status: FormalStepStatus::Completed,
            output_sha256: Some(commit.output_sha256.clone()),
            output_artifact_ref: Some(commit.commit_id.clone()),
            beichen_run_id: Some("beichen-formal-relationship-test".to_owned()),
            error_code: None,
            now_unix_ms: 1_800_000_000_900,
        })
        .expect("finish contribution commit");
    store
        .start_step(StartStepRequest {
            run_id: run.run_id.clone(),
            step_id: "05-finalize".to_owned(),
            step_kind: FormalStepKind::Finalize,
            attempt: 1,
            input_sha256: "6".repeat(64),
            input_artifact_refs: Vec::new(),
            now_unix_ms: 1_800_000_001_100,
        })
        .expect("start finalize");
    if native_with_ordinary_channel.is_some() {
        record_satisfied_barrier(
            &store, &run.run_id, "commit-applied", FormalBarrierKind::CommitApplied, 1_800_000_001_110,
        );
        let rejected = store.finalize_run(&run.run_id, FormalRunStatus::Completed,
            json!({"acceptance":"native_detachment_rejected"}), 1_800_000_001_125)
            .expect_err("formal tasks cannot remove a native binding");
        assert_eq!(rejected.kind(), yichen_xingshi_runtime::XingshiFormalErrorKind::InvalidTransition);
        let native = inspect.query_one(
            "SELECT channel_identity_index_json, revision, temporary_notes,
                    (SELECT count(*) FROM yichen_xingshi.relationship_account_bindings
                     WHERE workspace_id = $1 AND record_id = 'PID_NATIVE_BOUND') AS bindings
             FROM yichen_xingshi.relationship_records
             WHERE workspace_id = $1 AND person_id = 'PID_NATIVE_BOUND'",
            &[&WORKSPACE_ID],
        ).expect("native identity after rejected final transaction");
        assert_eq!(native.get::<_, serde_json::Value>("channel_identity_index_json"),
            serde_json::to_value(&native_channels).unwrap());
        assert_eq!(native.get::<_, i64>("revision"), 9);
        assert!(native.get::<_, Option<String>>("temporary_notes").is_none());
        assert_eq!(native.get::<_, i64>("bindings"), native_channels.len() as i64);
        let saved = inspect.query_one(
            "SELECT channel_identity_index_json, revision,
                    EXISTS(SELECT 1 FROM yichen_xingshi.relationship_account_bindings
                           WHERE workspace_id = $1 AND record_id = 'PID_SAVED_RELATIVE') AS has_binding
             FROM yichen_xingshi.relationship_records
             WHERE workspace_id = $1 AND person_id = 'PID_SAVED_RELATIVE'",
            &[&WORKSPACE_ID],
        ).expect("earlier ordinary channel removal is rolled back with the rejected native patch");
        assert_eq!(saved.get::<_, serde_json::Value>("channel_identity_index_json"), json!({"saved-account":"90001"}));
        assert_eq!(saved.get::<_, i64>("revision"), 7);
        assert!(saved.get::<_, bool>("has_binding"));
        let rollback = inspect.query_one(
            "SELECT (SELECT count(*) FROM yichen_xingshi.relationship_records WHERE origin_run_id = $1) AS people,
                    (SELECT count(*) FROM yichen_xingshi.relationship_person_edges WHERE origin_run_id = $1) AS edges,
                    (SELECT count(*) FROM yichen_xingshi.social_organizations WHERE workspace_id = $2) AS organizations,
                    (SELECT count(*) FROM yichen_xingshi.social_organization_memberships WHERE workspace_id = $2) AS memberships,
                    (SELECT count(*) FROM yichen_xingshi.formal_staged_commit_payloads WHERE run_id = $1) AS staged",
            &[&run.run_id, &WORKSPACE_ID],
        ).expect("whole proposal rollback retains recovery payload");
        for field in ["people", "edges", "organizations", "memberships"] {
            assert_eq!(rollback.get::<_, i64>(field), 0, "{field} must not survive rejected native detachment");
        }
        assert_eq!(rollback.get::<_, i64>("staged"), 1);
        manager.stop(StopReason::ApplicationShutdown).expect("stop isolated native-negative cluster");
        fs::remove_dir_all(root).expect("cleanup native-negative fixture");
        return;
    }
    inspect.execute(
        "UPDATE yichen_xingshi.relationship_records SET revision = 8
         WHERE workspace_id = $1 AND person_id = 'PID_SAVED_RELATIVE'",
        &[&WORKSPACE_ID],
    ).expect("concurrent saved person edit");
    let conflict = store.finalize_run(&run.run_id, FormalRunStatus::Completed,
        json!({"acceptance":"relationship_cas"}), 1_800_000_001_125).expect_err("stale person CAS must fail");
    assert_eq!(conflict.kind(), yichen_xingshi_runtime::XingshiFormalErrorKind::Conflict);
    let created_after_conflict: i64 = inspect.query_one(
        "SELECT count(*) FROM yichen_xingshi.relationship_records WHERE origin_run_id = $1",
        &[&run.run_id],
    ).expect("CAS rollback").get(0);
    assert_eq!(created_after_conflict, 0);
    inspect.execute(
        "UPDATE yichen_xingshi.relationship_records SET revision = 7
         WHERE workspace_id = $1 AND person_id = 'PID_SAVED_RELATIVE'",
        &[&WORKSPACE_ID],
    ).expect("restore isolated fixture's expected revision");
    // Finalize applies staged writes before it validates the complete barrier
    // matrix. Omit the final barrier once to prove that rollback preserves the
    // staging payload for the same run's immediate retry.
    assert!(
        store
            .finalize_run(
                &run.run_id,
                FormalRunStatus::Completed,
                json!({"acceptance":"relationship_and_membership"}),
                1_800_000_001_150,
            )
            .is_err()
    );
    let staged_after_failed_finalize: i64 = inspect
        .query_one(
            "SELECT count(*) FROM yichen_xingshi.formal_staged_commit_payloads WHERE run_id = $1",
            &[&run.run_id],
        )
        .expect("staging after failed finalize")
        .get(0);
    assert_eq!(staged_after_failed_finalize, 1);
    let relationships_after_failed_finalize: i64 = inspect
        .query_one(
            "SELECT count(*) FROM yichen_xingshi.relationship_records WHERE origin_run_id = $1",
            &[&run.run_id],
        )
        .expect("business rollback after failed finalize")
        .get(0);
    assert_eq!(relationships_after_failed_finalize, 0);
    record_satisfied_barrier(
        &store,
        &run.run_id,
        "commit-applied",
        FormalBarrierKind::CommitApplied,
        1_800_000_001_175,
    );
    store
        .finalize_run(
            &run.run_id,
            FormalRunStatus::Completed,
            json!({"acceptance":"relationship_and_membership"}),
            1_800_000_001_200,
        )
        .expect("finalize relationship and membership commit");

    let staged_after_successful_retry: i64 = inspect
        .query_one(
            "SELECT count(*) FROM yichen_xingshi.formal_staged_commit_payloads WHERE run_id = $1",
            &[&run.run_id],
        )
        .expect("staging after successful retry")
        .get(0);
    assert_eq!(staged_after_successful_retry, 0);
    let row = inspect
        .query_one(
            "SELECT relationship.record_id, membership.organization_id,
                    membership.relation_label, relationship.person_id,
                    relationship.objective_identity_attributes_json,
                    relationship.channel_identities_json,
                    relationship.channel_identity_index_json
             FROM yichen_xingshi.relationship_records AS relationship
             JOIN yichen_xingshi.relationship_account_bindings AS binding
               ON binding.workspace_id = relationship.workspace_id
              AND binding.record_id = relationship.record_id
              AND binding.account_key = 'qq-account'
              AND binding.account_value = '10001'
             JOIN yichen_xingshi.social_organization_memberships AS membership
               ON membership.workspace_id = relationship.workspace_id
              AND membership.person_record_id = relationship.record_id
             WHERE relationship.workspace_id = $1
               AND relationship.origin_run_id = $2
               AND membership.organization_id = 'organization-new'",
            &[&WORKSPACE_ID, &run.run_id],
        )
        .expect("new relationship and membership projection");
    assert_eq!(row.get::<_, String>("organization_id"), "organization-new");
    assert_eq!(row.get::<_, String>("relation_label"), "member");
    let objective: serde_json::Value = row.get("objective_identity_attributes_json");
    assert_eq!(objective, json!({"real_name":"Fixture Confirmed Human Name"}));
    let channels: serde_json::Value = row.get("channel_identities_json");
    assert_eq!(channels["unclassified"]["nicknames"], json!(["New Person"]));
    assert_eq!(channels["unclassified"]["account_ids"][0]["account_id"], "10001");
    let index: serde_json::Value = row.get("channel_identity_index_json");
    assert_eq!(index["qq-account"], "10001");
    let person_id: String = row.get("person_id");
    assert_ne!(person_id, "10001");
    assert_ne!(person_id, "New Person");

    let channel_less = inspect.query_one(
        "SELECT count(*) AS people, count(DISTINCT person_id) AS identities
         FROM yichen_xingshi.relationship_records
         WHERE workspace_id = $1 AND origin_run_id = $2
           AND person_id <> 'PID_SAVED_RELATIVE'
           AND channel_identity_index_json = '{}'::jsonb
           AND objective_identity_attributes_json = '{\"kinship\":\"relative\"}'::jsonb",
        &[&WORKSPACE_ID, &run.run_id],
    ).expect("same-label channel-less people retain distinct host identities");
    assert_eq!(channel_less.get::<_, i64>("people"), 129);
    assert_eq!(channel_less.get::<_, i64>("identities"), 129);
    let edge_origins = inspect.query_one(
        "SELECT count(*) AS edges, count(DISTINCT origin_item_index) AS origins,
                min(origin_item_index) AS first, max(origin_item_index) AS last
         FROM yichen_xingshi.relationship_person_edges
         WHERE workspace_id = $1 AND origin_run_id = $2",
        &[&WORKSPACE_ID, &run.run_id],
    ).expect("edge source ordinals across more than 128 first-person writes");
    assert_eq!(edge_origins.get::<_, i64>("edges"), 130);
    assert_eq!(edge_origins.get::<_, i64>("origins"), 130);
    assert_eq!(edge_origins.get::<_, i32>("first"), 0);
    assert_eq!(edge_origins.get::<_, i32>("last"), 129);
    let local_member = inspect.query_one(
        "SELECT person.person_id FROM yichen_xingshi.social_organization_memberships AS membership
         JOIN yichen_xingshi.relationship_records AS person
           ON person.workspace_id = membership.workspace_id AND person.record_id = membership.person_record_id
         WHERE membership.workspace_id = $1 AND membership.organization_id = 'organization-new'
           AND person.origin_run_id = $2 AND person.origin_item_index = 1",
        &[&WORKSPACE_ID, &run.run_id],
    ).expect("candidate membership resolves the final host-issued identity");
    assert!(local_member.get::<_, String>("person_id").starts_with("PID_"));
    let saved = inspect.query_one(
        "SELECT person.channel_identity_index_json, person.revision,
                EXISTS(SELECT 1 FROM yichen_xingshi.social_organization_memberships AS membership
                       WHERE membership.workspace_id = person.workspace_id
                         AND membership.person_record_id = person.record_id) AS is_member,
                EXISTS(SELECT 1 FROM yichen_xingshi.relationship_account_bindings AS binding
                       WHERE binding.workspace_id = person.workspace_id
                         AND binding.record_id = person.record_id) AS has_binding
         FROM yichen_xingshi.relationship_records AS person
         WHERE workspace_id = $1 AND person_id = 'PID_SAVED_RELATIVE'",
        &[&WORKSPACE_ID],
    ).expect("last-channel removal preserves the same saved person and membership");
    assert_eq!(saved.get::<_, serde_json::Value>("channel_identity_index_json"), json!({}));
    assert!(saved.get::<_, i64>("revision") > 7);
    assert!(saved.get::<_, bool>("is_member"));
    assert!(!saved.get::<_, bool>("has_binding"));

    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("stop isolated cluster");
    fs::remove_dir_all(root).expect("cleanup");
}
