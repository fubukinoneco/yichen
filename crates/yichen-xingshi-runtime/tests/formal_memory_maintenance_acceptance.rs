//! Opt-in, isolated PostgreSQL acceptance for native password-overlimit formal-memory maintenance.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_xingshi_runtime::{
    FORMAL_MEMORY_MAINTENANCE_REAUTH_PURPOSE, FormalMemoryM01PageEntry, FormalMemoryM01PageRequest,
    FormalMemoryMaintenanceAction, FormalMemoryMaintenanceRequest, OrganizerWriteLeaseRequest,
    OrganizerWriteScope, PostgresXingshiFormalStore, ReadingIncrementFenceDisposition,
    ReadingIncrementSnapshotRequest, ReleaseOrganizerWriteLeaseRequest,
    VerifiedFormalMemoryMaintenanceReauth, XINGSHI_FORMAL_BINDING_PROFILE_ID,
    XingshiFormalErrorKind, formal_memory_maintenance_candidate_sha256,
    xingshi_formal_migration_set,
};

static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);
const WORKSPACE_ID: &str = "workspace-formal-memory-maintenance";
const ACTOR_PERSON_ID: &str = "PID_FORMAL_MEMORY_ADMIN";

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
        purpose: FORMAL_MEMORY_MAINTENANCE_REAUTH_PURPOSE.to_owned(),
        decision: "yes".to_owned(),
        credential_revision: 1,
        issued_at_unix_ms: request.now_unix_ms,
        expires_at_unix_ms: request.now_unix_ms + 300_000,
        authentication_source: Default::default(),
    }
}

fn sample_m01_entry() -> FormalMemoryM01PageEntry {
    let information_id = "formal-maintenance-information-001";
    let final_hash = "a".repeat(64);
    FormalMemoryM01PageEntry {
        origin_m01_seq: 1,
        information_id: information_id.to_owned(),
        final_hash: final_hash.clone(),
        journal_content_hash: "b".repeat(64),
        inline_snapshot: json!({
            "schema_name": "beichen.final_standard_information",
            "schema_version": "1.0",
            "information_id": information_id,
            "final_hash": final_hash,
            "category": "human_message",
            "direction": "inbound",
            "received_at": "2026-08-30T08:00:00+08:00",
            "sent_at": null,
            "observed_at": null,
            "experience_order": 1,
            "path": {
                "ingress_domain": "yichen_native",
                "stable_endpoint": "beichen-global",
                "activity_scope": "maintenance-acceptance"
            },
            "actor": {
                "kind": "human",
                "external_id": "maintenance-user",
                "display_name": "Maintenance User"
            },
            "target": {
                "kind": "direct_session",
                "target_id": "maintenance-target",
                "thread_id": "maintenance-thread"
            },
            "audience": { "visibility": "direct", "channel_account_ids": ["maintenance-user"] },
            "content": [{ "kind": "text", "part_id": "part-1", "text": "Original memory body." }],
            "relations": [],
            "identity": {
                "status": "resolved", "revision": "identity-v1",
                "evidence": [{ "provider": "acceptance", "evidence_id": "identity-proof" }],
                "canonical_subject_id": "maintenance-user"
            },
            "governance": {
                "status": "resolved", "revision": "governance-v1",
                "evidence": [{ "provider": "acceptance", "evidence_id": "governance-proof" }],
                "administrative_identity": true
            },
            "completeness": { "status": "complete", "reasons": [] },
            "runtime": { "run_id": "maintenance-source-run" },
            "source_proof": {
                "adapter": "native", "connector_id": "desktop",
                "external_message_id": "maintenance-message-1"
            },
            "raw_evidence": {
                "status": "durable", "sha256": "c".repeat(64),
                "reference": "maintenance-evidence-1"
            },
            "source_revision": "maintenance-source-v1"
        }),
    }
}

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME and creates an isolated temporary PostgreSQL cluster"]
fn formal_memory_maintenance_preserves_source_and_watermark_while_advancing_revision_input() {
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME")
            .expect("YICHEN_POSTGRES_RUNTIME is required for this opt-in acceptance test"),
    )
    .canonicalize()
    .expect("PostgreSQL runtime path");
    let root = std::env::temp_dir().join(format!(
        "yichen-formal-memory-maintenance-{}-{}",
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
        .expect("isolated cluster");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start isolated cluster");
    let catalog = manager.database_catalog().expect("catalog");
    let key = WorkspaceDatabaseKey::new("d".repeat(32)).expect("database key");
    let target = DatabaseTarget::workspace(&key);
    catalog.ensure_workspace_database(&key).expect("database");
    catalog
        .apply_migrations(
            &target,
            &xingshi_formal_migration_set().expect("formal migration set"),
        )
        .expect("apply formal migrations");

    let store = PostgresXingshiFormalStore::new(catalog.connect(&target).expect("store"));
    let mut inspect = catalog.connect(&target).expect("inspect");
    let ingest_at = 1_800_000_000_000_u64;
    inspect
        .execute(
            "INSERT INTO yichen_xingshi.formal_settings
                (workspace_id, enabled, timezone_name, binding_profile_id, revision,
                 created_at_unix_ms, updated_at_unix_ms)
             VALUES ($1, false, 'Asia/Hong_Kong', $2, 1, $3, $3)",
            &[
                &WORKSPACE_ID,
                &XINGSHI_FORMAL_BINDING_PROFILE_ID,
                &(ingest_at as i64),
            ],
        )
        .expect("formal settings");
    let lease_id = "formal-maintenance-ingest".to_owned();
    assert!(
        store
            .acquire_organizer_write_lease(OrganizerWriteLeaseRequest {
                workspace_id: WORKSPACE_ID.to_owned(),
                lease_id: lease_id.clone(),
                holder_id: "maintenance-acceptance".to_owned(),
                scope: OrganizerWriteScope::FormalMemory,
                lease_duration_ms: 30_000,
                now_unix_ms: ingest_at,
            })
            .expect("acquire ingest lease")
            .is_some()
    );
    let ingest = store
        .ingest_formal_memory_page(FormalMemoryM01PageRequest {
            workspace_id: WORKSPACE_ID.to_owned(),
            write_lease_id: lease_id.clone(),
            source_cursor: 0,
            next_source_cursor: 1,
            source_high_watermark: 1,
            entries: vec![sample_m01_entry()],
            ingested_at_unix_ms: ingest_at,
        })
        .expect("ingest initial M01 memory");
    store
        .release_organizer_write_lease(ReleaseOrganizerWriteLeaseRequest {
            workspace_id: WORKSPACE_ID.to_owned(),
            lease_id,
            holder_id: "maintenance-acceptance".to_owned(),
            released_at_unix_ms: ingest_at + 1,
        })
        .expect("release ingest lease");
    assert_eq!(
        inspect
            .query_one(
                "SELECT count(*) FROM yichen_xingshi.organizer_write_leases
                 WHERE workspace_id = $1",
                &[&WORKSPACE_ID],
            )
            .expect("released write leases")
            .get::<_, i64>(0),
        0
    );
    let memory_id = ingest.canonical_memory_ids[0].clone();
    let ledger_row_bytes = |client: &mut postgres::Client| {
        client
            .query_one(
                "SELECT COALESCE(sum(octet_length(row_json::text)), 0)::bigint
                 FROM yichen_xingshi.backup_change_ledger
                 WHERE workspace_id = $1 AND table_name = 'formal_memory_records'",
                &[&WORKSPACE_ID],
            )
            .expect("formal memory backup change")
            .get::<_, i64>(0)
    };
    let initial_ledger_row_bytes = ledger_row_bytes(&mut inspect);
    let initial = store
        .formal_memory_maintenance_target(WORKSPACE_ID, &memory_id)
        .expect("initial maintenance target");
    assert_eq!(initial.revision, ingest_at);
    let legacy_alias = "formal-maintenance-legacy-alias";
    inspect
        .execute(
            "INSERT INTO yichen_xingshi.formal_memory_identity_aliases
                (workspace_id, alias_id, canonical_memory_id, alias_kind, created_at_unix_ms)
             VALUES ($1, $2, $3, 'm01_sequence', $4)",
            &[
                &WORKSPACE_ID,
                &legacy_alias,
                &memory_id,
                &(ingest_at as i64),
            ],
        )
        .expect("legacy formal-memory alias");
    assert_eq!(
        store
            .resolve_business_record_revision_at_modified_time(
                WORKSPACE_ID,
                "formal_memory",
                legacy_alias,
                ingest_at,
            )
            .expect("resolve formal memory alias by public modification time"),
        initial.revision
    );
    let original_created_at = initial.created_at_unix_ms;
    let original_watermark = store
        .formal_memory_m01_watermark(WORKSPACE_ID)
        .expect("initial M01 watermark");
    let recovery_readback = store
        .formal_memory_recovery_readback(
            WORKSPACE_ID,
            "formal-maintenance-information-001",
            &"a".repeat(64),
        )
        .expect("recovery readback")
        .expect("ingested information must be readable");
    assert_eq!(recovery_readback.origin_m01_seq, 1);
    assert_eq!(recovery_readback.canonical_memory_id, memory_id);
    assert_eq!(recovery_readback.formal_revision, ingest_at);
    assert_eq!(recovery_readback.highest_contiguous_origin_m01_seq, 1);
    assert_eq!(recovery_readback.readback_sha256.len(), 64);
    assert!(
        store
            .formal_memory_recovery_readback(
                WORKSPACE_ID,
                "formal-maintenance-information-missing",
                &"a".repeat(64),
            )
            .expect("absent readback")
            .is_none()
    );
    assert_eq!(
        store
            .formal_memory_recovery_readback(
                WORKSPACE_ID,
                "formal-maintenance-information-001",
                &"f".repeat(64),
            )
            .expect_err("mismatched source hash must not acknowledge recovery")
            .kind(),
        XingshiFormalErrorKind::StorageIntegrity
    );
    let original_progress_count = inspect
        .query_one(
            "SELECT count(*) FROM yichen_xingshi.organizer_period_progress WHERE workspace_id = $1",
            &[&WORKSPACE_ID],
        )
        .expect("initial progress count")
        .get::<_, i64>(0);

    let mut updated_zones = initial.zones.clone();
    updated_zones.body_parts = vec![json!({
        "kind": "text", "part_id": "human-revision", "text": "Human corrected memory body."
    })];
    let update = FormalMemoryMaintenanceRequest {
        workspace_id: WORKSPACE_ID.to_owned(),
        canonical_memory_id: memory_id.clone(),
        expected_revision: initial.revision,
        action: FormalMemoryMaintenanceAction::Update,
        zones: Some(updated_zones),
        reason: "Correct a human-verified transcription error.".to_owned(),
        actor_person_id: ACTOR_PERSON_ID.to_owned(),
        now_unix_ms: ingest_at + 10_000,
    };
    let good_reauth = verified_reauth(&update);
    let mut wrong_purpose = good_reauth.clone();
    wrong_purpose.purpose = "vote".to_owned();
    assert_eq!(
        store
            .maintain_formal_memory(&update, &wrong_purpose)
            .expect_err("wrong receipt purpose")
            .kind(),
        XingshiFormalErrorKind::InvalidRequest
    );
    let mut tampered_candidate = good_reauth.clone();
    tampered_candidate.candidate_sha256 = "f".repeat(64);
    assert_eq!(
        store
            .maintain_formal_memory(&update, &tampered_candidate)
            .expect_err("tampered candidate")
            .kind(),
        XingshiFormalErrorKind::InvalidRequest
    );
    let updated = store
        .maintain_formal_memory(&update, &good_reauth)
        .expect("human update");
    let updated_ledger_row_bytes = ledger_row_bytes(&mut inspect);
    assert_eq!(updated.target.revision, update.now_unix_ms);
    assert_eq!(updated.target.updated_at_unix_ms, updated.target.revision);
    assert_eq!(updated.receipt.organizer_input_seq, 2);
    assert_eq!(updated.receipt.origin_kind, "human_revision");
    assert_eq!(updated.target.created_at_unix_ms, original_created_at);
    assert_eq!(
        store
            .maintain_formal_memory(&update, &good_reauth)
            .expect_err("stale revision and receipt cannot replay")
            .kind(),
        XingshiFormalErrorKind::Conflict
    );

    let tombstone = FormalMemoryMaintenanceRequest {
        workspace_id: WORKSPACE_ID.to_owned(),
        canonical_memory_id: memory_id.clone(),
        expected_revision: updated.target.revision,
        action: FormalMemoryMaintenanceAction::Tombstone,
        zones: None,
        reason: "Human confirms this row should no longer be treated as valid memory.".to_owned(),
        actor_person_id: ACTOR_PERSON_ID.to_owned(),
        now_unix_ms: ingest_at + 20_000,
    };
    let tombstoned = store
        .maintain_formal_memory(&tombstone, &verified_reauth(&tombstone))
        .expect("structured tombstone");
    let final_ledger_row_bytes = ledger_row_bytes(&mut inspect);
    assert_eq!(tombstoned.target.revision, tombstone.now_unix_ms);
    assert_eq!(
        tombstoned.target.updated_at_unix_ms,
        tombstoned.target.revision
    );
    assert_eq!(tombstoned.receipt.organizer_input_seq, 3);
    assert_eq!(tombstoned.receipt.origin_kind, "error_replacement");
    assert_eq!(
        serde_json::to_value(&tombstoned.target.zones.memory_status).expect("status JSON")["state"],
        Value::String("damaged".to_owned())
    );
    assert_eq!(
        store
            .formal_memory_m01_watermark(WORKSPACE_ID)
            .expect("M01 watermark after maintenance"),
        original_watermark
    );
    let head = inspect
        .query_one(
            "SELECT highest_contiguous_organizer_input_seq
             FROM yichen_xingshi.formal_memory_organizer_commit_heads WHERE workspace_id = $1",
            &[&WORKSPACE_ID],
        )
        .expect("organizer input head")
        .get::<_, i64>(0);
    assert_eq!(head, 3);
    let visible_revisions = inspect
        .query(
            "SELECT input_revision, origin_kind, origin_m01_seq, memory_revision
             FROM yichen_xingshi.formal_memory_organizer_inputs
             WHERE workspace_id = $1 AND organizer_input_seq <= $2
             ORDER BY organizer_input_seq",
            &[&WORKSPACE_ID, &head],
        )
        .expect("daily organizer-visible inputs");
    assert_eq!(visible_revisions.len(), 3);
    let compact_metrics = inspect
        .query_one(
            "SELECT
                 sum(octet_length(input.organizer_input_json::text))::bigint AS compact_bytes,
                 sum(octet_length((
                     input.organizer_input_json || jsonb_build_object(
                         'final_standard_information', memory.final_standard_information_json
                     )
                 )::text))::bigint AS previous_full_bytes,
                 bool_and(NOT input.organizer_input_json ? 'final_standard_information') AS compact
             FROM yichen_xingshi.formal_memory_organizer_inputs AS input
             JOIN yichen_xingshi.formal_memory_identity_registry AS identity
               ON identity.workspace_id = input.workspace_id
              AND identity.canonical_memory_id = input.canonical_memory_id
             JOIN yichen_xingshi.formal_memory_records AS memory
               ON memory.workspace_id = identity.workspace_id
              AND memory.experienced_at_unix_ms = identity.experienced_at_unix_ms
              AND memory.memory_id = identity.physical_memory_id
             WHERE input.workspace_id = $1",
            &[&WORKSPACE_ID],
        )
        .expect("compact organizer input metrics");
    let compact_bytes = compact_metrics.get::<_, i64>("compact_bytes");
    let previous_full_bytes = compact_metrics.get::<_, i64>("previous_full_bytes");
    assert!(compact_metrics.get::<_, bool>("compact"));
    assert!(compact_bytes < previous_full_bytes);
    let backup_change_tables = inspect
        .query(
            "SELECT table_name, count(*)::bigint AS row_count
             FROM yichen_xingshi.backup_change_ledger
             WHERE workspace_id = $1 GROUP BY table_name ORDER BY table_name",
            &[&WORKSPACE_ID],
        )
        .expect("backup change table counts")
        .into_iter()
        .map(|row| {
            (
                row.get::<_, String>("table_name"),
                row.get::<_, i64>("row_count"),
            )
        })
        .collect::<Vec<_>>();
    println!("backup_change_tables={backup_change_tables:?}");
    assert_eq!(
        inspect
            .query_one(
                "SELECT count(*) FROM yichen_xingshi.backup_change_ledger
                 WHERE workspace_id = $1 AND table_name = 'formal_memory_records'",
                &[&WORKSPACE_ID],
            )
            .expect("coalesced formal memory changes")
            .get::<_, i64>(0),
        1
    );
    println!(
        "optimization_metrics compact_organizer_inputs_bytes={compact_bytes} previous_full_organizer_inputs_bytes={previous_full_bytes} formal_memory_change_rows_before=3 formal_memory_change_rows_after=1 formal_memory_change_bytes_before={} formal_memory_change_bytes_after={final_ledger_row_bytes}",
        initial_ledger_row_bytes + updated_ledger_row_bytes + final_ledger_row_bytes,
    );
    assert_eq!(
        visible_revisions[1].get::<_, String>("origin_kind"),
        "human_revision"
    );
    assert_eq!(
        visible_revisions[2].get::<_, String>("origin_kind"),
        "error_replacement"
    );
    assert!(
        visible_revisions[1]
            .get::<_, Option<i64>>("origin_m01_seq")
            .is_none()
    );
    assert_eq!(
        visible_revisions[2].get::<_, i64>("memory_revision"),
        i64::try_from(tombstoned.target.revision).expect("formal_memory_maintenance_acceptance::formal_memory_maintenance_preserves_source_and_watermark_while_advancing_revision_input: expected the operation to succeed")
    );
    assert_eq!(
        inspect
            .query_one(
                "SELECT count(*) FROM yichen_xingshi.organizer_period_progress WHERE workspace_id = $1",
                &[&WORKSPACE_ID],
            )
            .expect("progress count after maintenance")
            .get::<_, i64>(0),
        original_progress_count
    );
    let audit = inspect
        .query_one(
            "SELECT revision_json -> 'maintenance' ->> 'candidate_sha256' AS candidate,
                    revision_json -> 'maintenance' ->> 'reauth_purpose' AS purpose
             FROM yichen_xingshi.formal_memory_revisions
             WHERE workspace_id = $1 AND canonical_memory_id = $2 AND revision = $3",
            &[
                &WORKSPACE_ID,
                &memory_id,
                &i64::try_from(tombstoned.target.revision).expect("formal_memory_maintenance_acceptance::formal_memory_maintenance_preserves_source_and_watermark_while_advancing_revision_input: expected the operation to succeed"),
            ],
        )
        .expect("immutable maintenance audit");
    assert_eq!(
        audit.get::<_, String>("candidate"),
        tombstoned.receipt.candidate_sha256
    );
    assert_eq!(
        audit.get::<_, String>("purpose"),
        FORMAL_MEMORY_MAINTENANCE_REAUTH_PURPOSE
    );

    let source = store
        .read_formal_memory_increment_fenced(ReadingIncrementSnapshotRequest {
            workspace_id: WORKSPACE_ID.to_owned(),
            fence_id: "maintenance-source-read".to_owned(),
            holder_id: "maintenance-acceptance".to_owned(),
            lease_duration_ms: 30_000,
            history_generation: None,
            after_origin_m01_seq: 0,
            max_records: 1,
            max_output_bytes: 262_144,
            now_unix_ms: ingest_at + 30_000,
        })
        .expect("current revision remains a valid formal source record");
    assert_eq!(
        source.disposition,
        ReadingIncrementFenceDisposition::Acquired
    );
    assert_eq!(source.records.len(), 1);
    assert_eq!(source.records[0]["revision"], tombstoned.target.revision);
    assert_eq!(source.records[0]["memory_status"]["state"], "damaged");
    assert_eq!(
        source.records[0]["organizer_input"]["final_standard_information"]["information_id"],
        "formal-maintenance-information-001"
    );

    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("stop isolated cluster");
    fs::remove_dir_all(root).expect("remove isolated acceptance root");
}
