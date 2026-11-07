//! Opt-in M01 delivery -> M02 ingest -> isolated PostgreSQL functional recall.

use serde_json::{Value, json};
use std::{collections::BTreeSet, fs, path::PathBuf};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_xingshi_runtime::{
    FORMAL_MEMORY_MAINTENANCE_REAUTH_PURPOSE, FormalMemoryM01PageRequest,
    FormalMemoryMaintenanceAction, FormalMemoryMaintenanceRequest, OrganizerWriteLeaseRequest,
    OrganizerWriteScope, PostgresXingshiFormalStore, ReleaseOrganizerWriteLeaseRequest,
    RuntimeBusinessGetRequest, RuntimeBusinessQueryRequest, VerifiedFormalMemoryMaintenanceReauth,
    XINGSHI_FORMAL_BINDING_PROFILE_ID, formal_memory_maintenance_candidate_sha256,
    xingshi_formal_migration_set,
};

const WORKSPACE: &str = "workspace-interactive-memory";

fn query(dataset: &str, text: Option<&str>) -> RuntimeBusinessQueryRequest {
    RuntimeBusinessQueryRequest {
        workspace_id: WORKSPACE.to_owned(),
        dataset: dataset.to_owned(),
        query_text: text.map(str::to_owned),
        organization_id: None,
        activity_scope: None,
        limit: 50,
        offset: 0,
        max_output_bytes: 40_960,
    }
}

fn full_read(store: &PostgresXingshiFormalStore, row: &Value) -> Value {
    let mut text = String::new();
    let mut offset = 0;
    let record_id = row["record_id"].as_str().expect("record id");
    let modified_at = chrono::DateTime::parse_from_rfc3339(
        row["modified_at"]
            .as_str()
            .expect("public modification time"),
    )
    .expect("RFC3339 modification time")
    .timestamp_millis() as u64;
    let revision = store
        .resolve_business_record_revision_at_modified_time(
            WORKSPACE,
            "formal_memory",
            record_id,
            modified_at,
        )
        .expect("resolve existing public read reference");
    loop {
        let chunk = store
            .get_business_chunk_for_model(&RuntimeBusinessGetRequest {
                workspace_id: WORKSPACE.to_owned(),
                dataset: "formal_memory".to_owned(),
                record_id: record_id.to_owned(),
                revision,
                byte_offset: offset,
                max_output_bytes: 4096,
            })
            .expect("actual precise memory read");
        text.push_str(chunk["chunk_text"].as_str().expect("read text"));
        match chunk["next_offset"].as_u64() {
            Some(next) => offset = next,
            None => break,
        }
    }
    serde_json::from_str(&text).expect("complete canonical memory JSON")
}

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME and YICHEN_INTERACTIVE_MEMORY_PAGE from the Python delivery test"]
fn delivered_interactive_text_is_recalled_completely_without_protocol_noise() {
    let page_path =
        PathBuf::from(std::env::var_os("YICHEN_INTERACTIVE_MEMORY_PAGE").expect("real M01 page"));
    let page: Value = serde_json::from_slice(&fs::read(page_path).expect("read M01 page"))
        .expect("ExperiencePage JSON");
    assert_eq!(page["schema_version"], "1.0");
    assert_eq!(page["items"].as_array().expect("M01 items").len(), 9);
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../.tmp")
        .join(format!("interactive-memory-{}", std::process::id()));
    fs::create_dir_all(&root).expect("isolated root");
    let root = root.canonicalize().expect("canonical root");
    let credential = BootstrapCredential::from_secret("e".repeat(64)).expect("credential");
    PostgresClusterInitializer::new(&runtime, root.join("cluster"))
        .expect("initializer")
        .initialize(&credential)
        .expect("isolated cluster");
    let mut manager =
        PostgresProcessManager::new(&runtime, root.join("cluster"), credential).expect("manager");
    manager.start().expect("start isolated PostgreSQL");
    let catalog = manager.database_catalog().expect("catalog");
    let key = WorkspaceDatabaseKey::new("e".repeat(32)).expect("key");
    catalog
        .ensure_workspace_database(&key)
        .expect("isolated workspace");
    let target = DatabaseTarget::workspace(&key);
    catalog
        .apply_migrations(
            &target,
            &xingshi_formal_migration_set().expect("migrations"),
        )
        .expect("apply migrations");
    let store = PostgresXingshiFormalStore::new(catalog.connect(&target).expect("store"));
    let mut inspect = catalog.connect(&target).expect("setup connection");
    let now = 1_800_000_000_000_u64;
    inspect.execute("INSERT INTO yichen_xingshi.formal_settings (workspace_id, enabled, timezone_name, binding_profile_id, revision, created_at_unix_ms, updated_at_unix_ms) VALUES ($1,false,'Asia/Hong_Kong',$2,1,$3,$3)", &[&WORKSPACE, &XINGSHI_FORMAL_BINDING_PROFILE_ID, &(now as i64)]).expect("settings");
    store
        .acquire_organizer_write_lease(OrganizerWriteLeaseRequest {
            workspace_id: WORKSPACE.to_owned(),
            lease_id: "interactive-ingest".to_owned(),
            holder_id: "acceptance".to_owned(),
            scope: OrganizerWriteScope::FormalMemory,
            lease_duration_ms: 30_000,
            now_unix_ms: now,
        })
        .expect("ingest lease");

    // The desktop mapper is private to its binary. Read its five existing
    // ExperienceEntry fields unchanged, then deserialize the public ingest DTO.
    // No handcrafted final snapshots or additional cross-language schema.
    let entries: Vec<_> = page["items"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|item| {
            let snapshot = &item["envelope"]["content"]["inline_snapshot"];
            json!({
                "origin_m01_seq": item["sequence"],
                "information_id": snapshot["information_id"],
                "final_hash": snapshot["final_hash"],
                "journal_content_hash": item["content_hash"],
                "inline_snapshot": snapshot,
            })
        })
        .collect();
    let ingest: FormalMemoryM01PageRequest = serde_json::from_value(json!({
        "workspace_id": WORKSPACE, "write_lease_id": "interactive-ingest",
        "source_cursor": page["cursor"], "next_source_cursor": page["next_cursor"],
        "source_high_watermark": page["high_watermark"], "entries": entries,
        "ingested_at_unix_ms": now,
    }))
    .expect("existing ingest contract");
    let ingested = store
        .ingest_formal_memory_page(ingest.clone())
        .expect("ingest real M01");
    assert_eq!(ingested.canonical_memory_ids.len(), 9);
    assert_eq!(
        store
            .ingest_formal_memory_page(ingest)
            .expect("replay same M01 page")
            .duplicate_count,
        9
    );

    let all = store
        .query_business_page(&query("formal_memory", None))
        .expect("human formal table");
    let dialogue = store
        .query_business_page(&query("formal_memory_dialogue", None))
        .expect("dialogue table");
    assert_eq!(all["total"], 9);
    assert_eq!(dialogue["total"], 9);
    let mut evidence = Vec::new();
    for (phrase, count) in [
        ("Stage alpha", 1),
        ("Stage beta", 1),
        ("shelf forty-seven", 1),
        ("Final gamma", 1),
        ("Record-only delta", 1),
        ("The receiving window is Tuesday at 14:00.", 2),
        ("PRIVATE_PROTOCOL_TRACE_SENTINEL", 0),
        ("UNDELIVERED_CANDIDATE_SENTINEL", 0),
    ] {
        for dataset in ["formal_memory", "formal_memory_dialogue"] {
            let found = store
                .query_business_for_model_with_cursor(&query(dataset, Some(phrase)), None)
                .expect("actual model keyword recall");
            let rows = found["records"].as_array().expect("recall records");
            assert_eq!(rows.len(), count, "{dataset}: {phrase}");
            let mut reads = Vec::new();
            let mut sources = BTreeSet::new();
            for row in rows {
                assert!(
                    row.get("revision").is_none(),
                    "public recall keeps its existing shape"
                );
                let read = full_read(&store, row);
                let source = read["origin_m01_information_id"]
                    .as_str()
                    .expect("M01 provenance");
                let original = entries
                    .iter()
                    .find(|entry| entry["information_id"] == source)
                    .expect("original delivered information");
                assert_eq!(
                    read["body_parts"], original["inline_snapshot"]["content"],
                    "exact full body"
                );
                assert!(
                    sources.insert(source.to_owned()),
                    "no repeated source information"
                );
                reads.push(read);
            }
            evidence.push(
                json!({"dataset": dataset, "query": phrase, "count": count, "full_reads": reads}),
            );
        }
    }
    let scope = entries[0]["inline_snapshot"]["path"]["activity_scope"]
        .as_str()
        .expect("group scope");
    let context = store
        .query_business_for_model(&RuntimeBusinessQueryRequest {
            activity_scope: Some(scope.to_owned()),
            max_output_bytes: 1_048_576,
            ..query("formal_memory_context", None)
        })
        .expect("real automatic same-group context");
    let context_rows = context["records"].as_array().expect("context records");
    assert!(
        context_rows
            .iter()
            .all(|row| row["revision"] == now && row["created_at_unix_ms"] == now)
    );
    assert_eq!(
        context_rows.len(),
        8,
        "all current group members, not just the latest speaker"
    );
    for entry in &entries {
        let snapshot = &entry["inline_snapshot"];
        let matching: Vec<_> = context_rows
            .iter()
            .filter(|row| row["origin_m01_seq"] == entry["origin_m01_seq"])
            .collect();
        if snapshot["path"]["activity_scope"] == scope {
            assert_eq!(matching.len(), 1);
            assert_eq!(
                matching[0]["body_parts"], snapshot["content"],
                "context must retain whole body"
            );
        } else {
            assert!(
                matching.is_empty(),
                "other group must not leak into current context"
            );
        }
    }
    let serialized = serde_json::to_string(&context).expect("context JSON");
    for forbidden in [
        "PRIVATE_PROTOCOL_TRACE_SENTINEL",
        "UNDELIVERED_CANDIDATE_SENTINEL",
        "Other-room epsilon",
    ] {
        assert!(!serialized.contains(forbidden));
    }
    // Exercise real maintenance in this isolated database. The test receipt is
    // the same verified-reauth fixture used by formal maintenance acceptance.
    let edited_body = json!([{"kind": "text", "part_id": "corrected-text", "text":
        "Corrected alpha: the inventory inspection was deferred until Wednesday."}]);
    store
        .release_organizer_write_lease(ReleaseOrganizerWriteLeaseRequest {
            workspace_id: WORKSPACE.to_owned(),
            lease_id: "interactive-ingest".to_owned(),
            holder_id: "acceptance".to_owned(),
            released_at_unix_ms: now + 1,
        })
        .expect("release ingest lease before maintenance");
    let initial = store
        .formal_memory_maintenance_target(WORKSPACE, &ingested.canonical_memory_ids[1])
        .expect("real source maintenance target");
    let mut zones = initial.zones.clone();
    zones.body_parts = edited_body.as_array().expect("body parts").clone();
    let update = FormalMemoryMaintenanceRequest {
        workspace_id: WORKSPACE.to_owned(),
        canonical_memory_id: initial.canonical_memory_id.clone(),
        expected_revision: initial.revision,
        action: FormalMemoryMaintenanceAction::Update,
        zones: Some(zones),
        reason: "Acceptance correction of synthetic inventory text.".to_owned(),
        actor_person_id: "PID_INTERACTIVE_ACCEPTANCE".to_owned(),
        now_unix_ms: now + 10_000,
    };
    let candidate_sha256 =
        formal_memory_maintenance_candidate_sha256(&update).expect("existing reauth candidate");
    let reauth = VerifiedFormalMemoryMaintenanceReauth {
        receipt_id: format!("reauth_{}", &candidate_sha256[..24]),
        actor_person_id: update.actor_person_id.clone(),
        proposal_id: format!("memmaint:{}", &candidate_sha256[..32]),
        candidate_sha256,
        purpose: FORMAL_MEMORY_MAINTENANCE_REAUTH_PURPOSE.to_owned(),
        decision: "yes".to_owned(),
        credential_revision: 1,
        issued_at_unix_ms: update.now_unix_ms,
        expires_at_unix_ms: update.now_unix_ms + 300_000,
        authentication_source: Default::default(),
    };
    let updated = store
        .maintain_formal_memory(&update, &reauth)
        .expect("real isolated memory maintenance");
    assert!(updated.target.revision > initial.revision);
    assert_eq!(
        updated.target.created_at_unix_ms,
        initial.created_at_unix_ms
    );
    let edited_context = store
        .query_business_for_model(&RuntimeBusinessQueryRequest {
            activity_scope: Some(scope.to_owned()),
            max_output_bytes: 1_048_576,
            ..query("formal_memory_context", None)
        })
        .expect("context after memory revision changes");
    let edited = edited_context["records"]
        .as_array()
        .expect("edited context rows")
        .iter()
        .find(|row| row["origin_m01_seq"] == 2)
        .expect("edited stage");
    assert_eq!(edited["revision"], updated.target.revision);
    assert_eq!(edited["created_at_unix_ms"], initial.created_at_unix_ms);
    assert_eq!(edited["body_parts"], edited_body);
    let restore_error_memory_id = &ingested.canonical_memory_ids[0];
    inspect.execute(
        "INSERT INTO yichen_xingshi.restore_row_errors (workspace_id, table_name, target_key_sha256, target_key_json, source_row_key, source_kind, source_id, operation, error_code, source_row_json, created_at_unix_ms, updated_at_unix_ms) VALUES ($1,'formal_memory_records',$2,$3,'row','baseline','acceptance-backup','snapshot','fixture.damaged','{}'::jsonb,$4,$4)",
        &[&WORKSPACE, &"f".repeat(64), &json!({"memory_id": restore_error_memory_id, "experienced_at_unix_ms": 0}), &(now as i64)],
    ).expect("existing restore-error fixture");
    let restore_error_formal_page = store
        .query_business_page(&query("formal_memory", None))
        .expect("human table retains restore error placeholder");
    assert_eq!(restore_error_formal_page["total"], 9);
    assert!(
        restore_error_formal_page["records"]
            .as_array()
            .expect("human rows")
            .iter()
            .any(|row| row["record_id"] == *restore_error_memory_id
                && row["record_kind"] == "restore_error")
    );
    let restore_error_context = store
        .query_business_for_model(&RuntimeBusinessQueryRequest {
            activity_scope: Some(scope.to_owned()),
            max_output_bytes: 1_048_576,
            ..query("formal_memory_context", None)
        })
        .expect("restore error must not break other whole context rows");
    let unaffected_rows = restore_error_context["records"]
        .as_array()
        .expect("unaffected rows");
    assert_eq!(unaffected_rows.len(), 7);
    assert!(
        unaffected_rows
            .iter()
            .all(|row| row["record_id"] != *restore_error_memory_id)
    );
    assert!(
        unaffected_rows
            .iter()
            .any(|row| row["origin_m01_seq"] == 5 && row["revision"] == now)
    );
    let results = json!({
        "status": "passed", "source": "real delivery ACK -> M01 ExperiencePage -> M02 -> isolated PostgreSQL",
        "isolated_cluster": root, "m01_high_watermark": page["high_watermark"],
        "ingested_count": 9, "m01_replay_duplicate_count": 9,
        "formal_memory_total": all["total"], "dialogue_total": dialogue["total"],
        "queries_and_precise_reads": evidence, "same_group_full_context": context,
        "edited_same_group_full_context": edited_context,
        "restore_error_formal_page": restore_error_formal_page,
        "restore_error_same_group_context": restore_error_context,
        "real_maintenance": {
            "canonical_memory_id": initial.canonical_memory_id,
            "before_revision": initial.revision, "after_revision": updated.target.revision,
            "created_at_before": initial.created_at_unix_ms,
            "created_at_after": updated.target.created_at_unix_ms,
            "receipt": updated.receipt,
        },
        "assertions": ["all three published stages present", "tail beyond preview searchable and exact-readable",
            "no_reply human input retained", "same text from two events retained with distinct source IDs",
            "same response ACK and M01 page replay do not duplicate", "no private tool protocol or unacknowledged candidate",
            "same-group context includes all speakers and excludes another group", "body parts equal their original M01 snapshots"],
        "boundary": "Desktop private page mapper is field-mapped into its existing public ingest DTO; UI, host read-time reconciliation and real runner handoff have separate focused tests."
    });
    if let Some(path) = std::env::var_os("YICHEN_INTERACTIVE_MEMORY_RESULTS") {
        fs::write(
            path,
            serde_json::to_vec_pretty(&results).expect("result JSON"),
        )
        .expect("save functional evidence");
    }
    drop(inspect);
    drop(store);
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("stop isolated cluster");
}
