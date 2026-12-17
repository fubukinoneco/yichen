//! Opt-in listing and audit-origin acceptance against fresh isolated PostgreSQL clusters.

use serde_json::{Value, json};
use std::{fs, path::PathBuf};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_xingshi_runtime::{
    FormalMemoryM01PageEntry, FormalMemoryM01PageRequest, FormalMemoryRecallSourcePath, OrganizerWriteLeaseRequest,
    OrganizerWriteScope, PostgresXingshiFormalStore, RuntimeBusinessGetRequest,
    RuntimeBusinessQueryRequest, XINGSHI_FORMAL_BINDING_PROFILE_ID, xingshi_formal_migration_set,
};

fn entry(seq: u64, category: &str, actor: Value, content: Value) -> FormalMemoryM01PageEntry {
    let information_id = format!("dialogue-information-{seq}");
    let hash = format!("{seq:064x}");
    FormalMemoryM01PageEntry {
        origin_m01_seq: seq,
        information_id: information_id.clone(),
        final_hash: hash.clone(),
        journal_content_hash: "b".repeat(64),
        inline_snapshot: json!({
            "schema_name":"beichen.final_standard_information", "schema_version":"1.0",
            "information_id":information_id, "final_hash":hash,
            "category":category, "direction":if category == "beichen_expression" {"outbound"} else {"inbound"},
            "received_at":"2026-08-30T08:00:00+08:00", "sent_at":null, "observed_at":null,
            "experience_order":seq,
            "path":{"ingress_domain":"external_channel", "stable_endpoint":"qq:bot", "activity_scope":"group:demo"},
            "actor":actor,
            "target":{"kind":"direct_session", "target_id":"target", "thread_id":"thread"},
            "audience":{"visibility":"direct", "channel_account_ids":["user"]},
            "content":content, "relations":[],
            "identity":{"status":"resolved", "revision":"identity-v1", "evidence":[]},
            "governance":{"status":"resolved", "revision":"governance-v1", "evidence":[]},
            "completeness":{"status":"complete", "reasons":[]},
            "runtime":{"run_id":"dialogue-source"},
            "source_proof":{"adapter":"test", "external_message_id":format!("message-{seq}")},
            "raw_evidence":{"status":"durable", "sha256":"c".repeat(64), "reference":"evidence"},
            "source_revision":"source-v1"
        }),
    }
}

fn formal_audit_chain(parent_seq: u64, job_id: &str) -> Vec<FormalMemoryM01PageEntry> {
    [
        ("inbound", "automation_wakeup", "xingshi_formal", "xingshi_graph", "xingshi_formal"),
        ("outbound", "beichen_expression", "xingshi_formal", "xingshi_formal", "xingshi_formal"),
        ("internal", "beichen_thought", "beichen.model_output_adapter", "beichen.llm_gateway", "provider-reasoning-output-v1"),
        ("internal", "system_notification", "beichen.runtime", "beichen.runtime.lifecycle", "runtime-lifecycle-v1"),
        ("internal", "system_notification", "beichen.runtime.outbox", "beichen.response_delivery", "response-outbox-v1"),
    ].into_iter().enumerate().map(|(index, (direction, category, adapter, connector, protocol))| {
        let seq = parent_seq + index as u64;
        let mut audit = entry(
            seq,
            category,
            json!({"kind":"system_component"}),
            json!([{"kind":"text", "part_id":"p1", "text":"Prior formal cognition processing"}]),
        );
        audit.inline_snapshot["direction"] = json!(direction);
        audit.inline_snapshot["path"] = json!({"ingress_domain":"system_internal", "stable_endpoint":"module:xingshi_graph", "activity_scope":format!("activity:{job_id}")});
        audit.inline_snapshot["source_proof"] = json!({"adapter":adapter, "connector_id":connector, "protocol":protocol,
            "external_message_id":format!("xsf:{job_id}:analysis-l01-0001:a1:{}", "b".repeat(64))});
        audit.inline_snapshot["extensions"] = json!([{"namespace":"beichen.xingshi", "type_name":"formal_audit", "version":"1", "visibility":"fact_only", "value":{"job_id":job_id}}]);
        if index != 0 {
            audit.inline_snapshot["relations"] = json!([{"kind":"reply", "reference_id":format!("dialogue-information-{parent_seq}"), "reference_revision":format!("{parent_seq:064x}")}]);
        }
        audit
    }).collect()
}

fn query(dataset: &str, offset: u64) -> RuntimeBusinessQueryRequest {
    RuntimeBusinessQueryRequest {
        workspace_id: "workspace-dialogue".to_owned(),
        dataset: dataset.to_owned(),
        query_text: None,
        organization_id: None,
        activity_scope: None,
        limit: 2,
        offset,
        max_output_bytes: 40_960,
    }
}

fn isolated_postgres() -> (PostgresProcessManager, DatabaseTarget) {
    let runtime =
        PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("PostgreSQL runtime"));
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
        .canonicalize().expect("canonical workspace");
    let temporary = workspace.join(".tmp");
    fs::create_dir_all(&temporary).expect("workspace temporary parent");
    let temporary = temporary.canonicalize().expect("canonical temporary parent");
    assert!(temporary.starts_with(&workspace), "fixture parent must remain inside the workspace");
    let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .expect("fixture nonce clock").as_nanos();
    let root = temporary.join(format!("formal-memory-dialogue-{}-{nonce}", std::process::id()));
    fs::create_dir(&root).expect("fresh isolated root must not already exist");
    let root = root.canonicalize().expect("canonical root");
    let credential = BootstrapCredential::from_secret("d".repeat(64)).expect("credential");
    PostgresClusterInitializer::new(&runtime, root.join("cluster"))
        .expect("initializer")
        .initialize(&credential)
        .expect("cluster");
    let mut manager =
        PostgresProcessManager::new(&runtime, root.join("cluster"), credential).expect("manager");
    manager.start().expect("start");
    let catalog = manager.database_catalog().expect("catalog");
    let key = WorkspaceDatabaseKey::new("d".repeat(32)).expect("key");
    catalog.ensure_workspace_database(&key).expect("database");
    let target = DatabaseTarget::workspace(&key);
    catalog
        .apply_migrations(
            &target,
            &yichen_jobs::job_migration_set().expect("jobs migrations"),
        )
        .expect("install the real queue required by manual claim admission");
    catalog
        .apply_migrations(
            &target,
            &xingshi_formal_migration_set().expect("migrations"),
        )
        .expect("apply");
    let mut inspect = catalog.connect(&target).expect("inspect");
    assert!(
        inspect
            .query_one("SELECT to_regclass('yichen_jobs.queue') IS NOT NULL", &[])
            .expect("required queue relation")
            .get::<_, bool>(0),
        "manual claim admission requires the migrated jobs queue"
    );
    drop(inspect);
    drop(catalog);
    (manager, target)
}

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME; creates an isolated cluster under workspace .tmp"]
fn audit_only_archive_consumption_is_exact_in_postgres() {
    const WORKSPACE: &str = "workspace-archive-audit";
    let (mut manager, target) = isolated_postgres();
    {
        let catalog = manager.database_catalog().expect("archive catalog");
        let store = PostgresXingshiFormalStore::new(catalog.connect(&target).expect("archive owner"));
        let mut inspect = catalog.connect(&target).expect("archive observer");
        let now = 1_800_000_000_000;
        inspect.execute("INSERT INTO yichen_xingshi.formal_settings (workspace_id, enabled, timezone_name, binding_profile_id, revision, created_at_unix_ms, updated_at_unix_ms) VALUES ($1,false,'Asia/Hong_Kong',$2,1,$3,$3)", &[&WORKSPACE, &XINGSHI_FORMAL_BINDING_PROFILE_ID, &(now as i64)])
            .expect("archive workspace settings required by canonical memory allocation");
        store.acquire_organizer_write_lease(OrganizerWriteLeaseRequest {
            workspace_id: WORKSPACE.to_owned(), lease_id: "archive-ingest".to_owned(),
            holder_id: "acceptance".to_owned(), scope: OrganizerWriteScope::FormalMemory,
            lease_duration_ms: 30_000, now_unix_ms: now,
        }).expect("archive ingest lease");
        let job_id = format!("xjob_{}", "a".repeat(32));
        let mut entries = vec![entry(1, "human_message", json!({"kind":"human", "channel_account_id":"user"}),
            json!([{"kind":"text", "part_id":"p1", "text":"Ordinary business source"}]))];
        entries.extend(formal_audit_chain(2, &job_id));
        let reasoning = entries[3].clone();
        assert!(store.audit_only_consumption_readback(WORKSPACE, &reasoning).unwrap().is_none(),
            "source metadata alone cannot sign an uncommitted origin");
        assert!(store.audit_only_origin_candidates(WORKSPACE, 0, 10).unwrap().is_empty());
        let page = FormalMemoryM01PageRequest {
            workspace_id: WORKSPACE.to_owned(), write_lease_id: "archive-ingest".to_owned(),
            source_cursor: 0, next_source_cursor: 6, source_high_watermark: 6,
            entries: entries.clone(), ingested_at_unix_ms: now,
        };
        let ingested = store.ingest_formal_memory_page(page.clone()).expect("actual ordinary and audit ingest");
        assert_eq!(ingested.canonical_memory_ids.len(), 1);
        let receipt = store.audit_only_consumption_readback(WORKSPACE, &reasoning)
            .expect("actual committed audit query").expect("derived provider reasoning origin");
        assert_eq!(receipt.receipt_schema_version, 1);
        assert_eq!(receipt.workspace_id, WORKSPACE);
        assert_eq!(receipt.information_id, reasoning.information_id);
        assert_eq!(receipt.origin_m01_seq, 4);
        assert_eq!(receipt.final_hash, reasoning.final_hash);
        assert_eq!(receipt.journal_content_hash, reasoning.journal_content_hash);
        assert_eq!(receipt.audit_job_id, job_id);
        assert_eq!(receipt.ingested_at_unix_ms, now);
        assert_eq!(receipt.highest_contiguous_origin_m01_seq, 6);
        assert_eq!(receipt.readback_sha256.len(), 64);
        assert_eq!(store.audit_only_consumption_readback(WORKSPACE, &reasoning).unwrap(), Some(receipt.clone()));
        assert_eq!(store.ingest_formal_memory_page(page).expect("exact page replay").duplicate_count, 6);
        assert_eq!(store.audit_only_consumption_readback(WORKSPACE, &reasoning).unwrap(), Some(receipt.clone()));

        assert!(store.audit_only_consumption_readback("workspace-other", &reasoning).unwrap().is_none());
        for excluded in entries.iter().filter(|source| source.origin_m01_seq != 4) {
            assert!(store.audit_only_consumption_readback(WORKSPACE, excluded).unwrap().is_none(),
                "ordinary, first/final and operational sources are not archive reasoning");
        }
        for field in ["seq", "final_hash", "journal_hash", "parent", "job"] {
            let mut wrong = reasoning.clone();
            match field {
                "seq" => wrong.origin_m01_seq += 1,
                "final_hash" => { wrong.final_hash = "f".repeat(64); wrong.inline_snapshot["final_hash"] = json!(wrong.final_hash); }
                "journal_hash" => wrong.journal_content_hash = "e".repeat(64),
                "parent" => wrong.inline_snapshot["relations"][0]["reference_revision"] = json!("d".repeat(64)),
                _ => {
                    let foreign_job = format!("xjob_{}", "b".repeat(32));
                    wrong.inline_snapshot["extensions"][0]["value"]["job_id"] = json!(foreign_job);
                    wrong.inline_snapshot["path"]["activity_scope"] = json!(format!("activity:{foreign_job}"));
                    wrong.inline_snapshot["source_proof"]["external_message_id"] = json!(format!("xsf:{foreign_job}:analysis-l01-0001:a1:{}", "b".repeat(64)));
                }
            }
            assert!(store.audit_only_consumption_readback(WORKSPACE, &wrong).is_err(), "reject exact-binding drift: {field}");
        }
        let mut untrusted = reasoning.clone();
        untrusted.inline_snapshot["source_proof"]["adapter"] = json!("external.adapter");
        assert!(store.audit_only_consumption_readback(WORKSPACE, &untrusted).unwrap().is_none());
        assert!(store.formal_memory_recovery_readback(WORKSPACE, &reasoning.information_id,
            &reasoning.final_hash).unwrap().is_none(), "audit receipt never widens formal recovery");

        let mut after = 0;
        let mut candidates = Vec::new();
        loop {
            let page = store.audit_only_origin_candidates(WORKSPACE, after, 2).unwrap();
            if page.is_empty() { break; }
            assert!(page.len() <= 2);
            for candidate in page {
                assert!(candidate.origin_m01_seq > after);
                after = candidate.origin_m01_seq;
                candidates.push(after);
            }
        }
        assert_eq!(candidates, (2..=6).collect::<Vec<_>>(), "candidate paging is audit-only, not archive authorization");
        assert!(store.audit_only_origin_candidates("workspace-other", 0, 10).unwrap().is_empty());
        for limit in [0, 11] {
            assert!(store.audit_only_origin_candidates(WORKSPACE, 0, limit).is_err());
        }
        store.ingest_formal_memory_page(FormalMemoryM01PageRequest {
            workspace_id: WORKSPACE.to_owned(), write_lease_id: "archive-ingest".to_owned(),
            source_cursor: 6, next_source_cursor: 7, source_high_watermark: 7,
            entries: vec![entry(7, "human_message", json!({"kind":"human", "channel_account_id":"user"}),
                json!([{"kind":"text", "part_id":"p1", "text":"Later ordinary source"}]))],
            ingested_at_unix_ms: now,
        }).expect("advance watermark with an unrelated ordinary source");
        let advanced = store.audit_only_consumption_readback(WORKSPACE, &reasoning).unwrap().unwrap();
        assert_eq!(advanced.highest_contiguous_origin_m01_seq, 7);
        assert_ne!(advanced.readback_sha256, receipt.readback_sha256);
        let mut expected = receipt;
        expected.highest_contiguous_origin_m01_seq = 7;
        expected.readback_sha256 = advanced.readback_sha256.clone();
        assert_eq!(advanced, expected, "a later watermark never changes origin identity");
        let row = inspect.query_one(
            "SELECT count(*), count(*) FILTER (WHERE destination_kind='audit_only' AND memory_id IS NULL)
             FROM yichen_xingshi.formal_memory_m01_origins WHERE workspace_id=$1", &[&WORKSPACE],
        ).expect("committed origins after replay and rejected reads");
        assert_eq!((row.get::<_, i64>(0), row.get::<_, i64>(1)), (7, 5));
    }
    manager.stop(StopReason::ApplicationShutdown).expect("stop archive-owned cluster");
}

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME; creates an isolated cluster under workspace .tmp"]
fn dialogue_count_pages_and_provenance_are_filtered_in_postgres() {
    let (mut manager, target) = isolated_postgres();
    let catalog = manager.database_catalog().expect("catalog");
    let store = PostgresXingshiFormalStore::new(catalog.connect(&target).expect("store"));
    let mut inspect = catalog.connect(&target).expect("inspect");
    let now = 1_800_000_000_000_u64;
    inspect.execute("INSERT INTO yichen_xingshi.formal_settings (workspace_id, enabled, timezone_name, binding_profile_id, revision, created_at_unix_ms, updated_at_unix_ms) VALUES ($1,false,'Asia/Hong_Kong',$2,1,$3,$3)", &[&"workspace-dialogue", &XINGSHI_FORMAL_BINDING_PROFILE_ID, &(now as i64)]).expect("settings");
    store
        .acquire_organizer_write_lease(OrganizerWriteLeaseRequest {
            workspace_id: "workspace-dialogue".to_owned(),
            lease_id: "dialogue-ingest".to_owned(),
            holder_id: "acceptance".to_owned(),
            scope: OrganizerWriteScope::FormalMemory,
            lease_duration_ms: 30_000,
            now_unix_ms: now,
        })
        .expect("lease");
    let human = json!({"kind":"human", "channel_account_id":"user", "display_name_snapshot":"Historical name"});
    let text = |value: &str| json!([{"kind":"text", "part_id":"p1", "text":value}]);
    let entries = vec![
        entry(1, "human_message", human.clone(), text("First dialogue")),
        entry(
            2,
            "tool_event",
            human.clone(),
            text("Tool output is not dialogue"),
        ),
        entry(
            3,
            "beichen_expression",
            json!({"kind":"beichen", "channel_account_id":"assistant"}),
            text(&"界".repeat(20_000)),
        ),
        entry(
            4,
            "system_notification",
            human.clone(),
            text("System output"),
        ),
        entry(
            5,
            "interaction_response",
            json!({"kind":"unknown", "channel_account_id":"unresolved-user"}),
            text("Unknown actor is still a real reply"),
        ),
        entry(
            6,
            "beichen_expression",
            human.clone(),
            json!([{"kind":"structured", "part_id":"p1", "content_type":"beichen.response.error", "data":{"message":"failure"}}]),
        ),
        entry(
            7,
            "human_message",
            human.clone(),
            json!([{"kind":"structured", "part_id":"p1", "content_type":"emoji", "data":{"content":"123"}}]),
        ),
        entry(
            8,
            "human_message",
            human.clone(),
            json!([{"kind":"structured", "part_id":"p1", "content_type":"system_hint", "data":{"content":"flow"}}]),
        ),
        entry(9, "beichen_thought", human.clone(), text("Private thought")),
        entry(10, "human_message", human.clone(), text("Damaged record")),
        entry(
            11,
            "human_message",
            human.clone(),
            json!([{"kind":"attachment", "part_id":"p1", "durable_reference":"attachment-1", "media_type":"image", "filename":"picture.png"}]),
        ),
        entry(
            12,
            "human_message",
            human.clone(),
            json!([{"kind":"mention", "part_id":"p1", "channel_account_id":"mentioned-user"}]),
        ),
        entry(
            13,
            "human_message",
            human.clone(),
            json!([{"kind":"reference", "part_id":"p1", "reference_id":"quoted-message", "reference_kind":"message"}]),
        ),
        entry(14, "human_message", human.clone(), text("Unknown type")),
    ];
    store
        .ingest_formal_memory_page(FormalMemoryM01PageRequest {
            workspace_id: "workspace-dialogue".to_owned(),
            write_lease_id: "dialogue-ingest".to_owned(),
            source_cursor: 0,
            next_source_cursor: 14,
            source_high_watermark: 14,
            entries,
            ingested_at_unix_ms: now,
        })
        .expect("ingest real source closure");
    inspect.execute("UPDATE yichen_xingshi.formal_memory_records SET memory_status='damaged', status_report_json='{}'::jsonb, body_parts_json='[{}]'::jsonb WHERE workspace_id=$1 AND origin_m01_seq=10", &[&"workspace-dialogue"]).expect("damage fixture");
    inspect.execute("UPDATE yichen_xingshi.formal_memory_records SET memory_status='conflict', status_report_json='{}'::jsonb WHERE workspace_id=$1 AND origin_m01_seq=1", &[&"workspace-dialogue"]).expect("conflicted dialogue remains readable");
    inspect.execute("UPDATE yichen_xingshi.formal_memory_records SET memory_type='unknown.human_message' WHERE workspace_id=$1 AND origin_m01_seq=14", &[&"workspace-dialogue"]).expect("unknown fixture");
    let first = store
        .query_business_page(&query("formal_memory_dialogue", 0))
        .expect("first dialogue page");
    let second = store
        .query_business_page(&query("formal_memory_dialogue", 2))
        .expect("second dialogue page");
    assert_eq!(first["total"], 7);
    assert_eq!(first["page_count"], 4);
    assert_eq!(first["next_offset"], 2);
    assert_eq!(second["total"], 7);
    assert_eq!(second["next_offset"], 4);
    let rows = first["records"]
        .as_array()
        .expect("records")
        .iter()
        .chain(second["records"].as_array().expect("records"))
        .collect::<Vec<_>>();
    assert_eq!(
        rows.iter()
            .map(|row| row["origin_m01_seq"].as_u64().expect("seq"))
            .collect::<Vec<_>>(),
        vec![1, 3, 5, 7]
    );
    assert_eq!(rows[0]["sender_label"], "Historical name");
    assert_eq!(rows[0]["source_channel"], "external_channel / qq:bot");
    assert_eq!(rows[0]["source_activity_scope"], "group:demo");
    assert_eq!(rows[1]["sender_label"], "assistant");
    assert_eq!(rows[1]["memory_type"], "outbound.beichen_expression");
    assert_eq!(
        rows[1]["content_preview"]
            .as_str()
            .expect("preview")
            .chars()
            .count(),
        512
    );
    assert_eq!(rows[1]["content_preview_truncated"], true);
    assert_eq!(rows[2]["sender_label"], "unresolved-user");
    assert_eq!(rows[3]["content_preview"], "[structured:emoji]");
    let third = store
        .query_business_page(&query("formal_memory_dialogue", 4))
        .expect("media and mention page");
    let fourth = store
        .query_business_page(&query("formal_memory_dialogue", 6))
        .expect("reference page");
    assert_eq!(third["records"][0]["origin_m01_seq"], 11);
    assert_eq!(third["records"][1]["origin_m01_seq"], 12);
    assert_eq!(fourth["records"][0]["origin_m01_seq"], 13);
    assert_eq!(fourth["next_offset"], Value::Null);
    let all = store
        .query_business_page(&query("formal_memory", 0))
        .expect("all memory preserved");
    assert_eq!(all["total"], 14);
    assert_eq!(all["records"][0]["sender_label"], "Historical name");
    let mut search = query("formal_memory_dialogue", 0);
    search.query_text = Some("Tool output".to_owned());
    assert_eq!(
        store
            .query_business_page(&search)
            .expect("filter before count")["total"],
        0
    );
    let mut other = query("formal_memory_dialogue", 0);
    other.workspace_id = "other-workspace".to_owned();
    assert_eq!(
        store.query_business_page(&other).expect("scope isolated")["total"],
        0
    );
    let restored_id = rows[0]["record_id"].as_str().expect("record id");
    assert_eq!(rows[0]["memory_status"], "conflict");
    inspect.execute("INSERT INTO yichen_xingshi.restore_row_errors (workspace_id, table_name, target_key_sha256, target_key_json, source_row_key, source_kind, source_id, operation, error_code, source_row_json, created_at_unix_ms, updated_at_unix_ms) VALUES ($1,'formal_memory_records',$2,$3,'row','baseline','backup','snapshot','fixture.damaged','{}'::jsonb,$4,$4)", &[&"workspace-dialogue", &"f".repeat(64), &json!({"memory_id":restored_id,"experienced_at_unix_ms":0}), &(now as i64)]).expect("restore error fixture");
    assert_eq!(
        store
            .query_business_page(&query("formal_memory_dialogue", 0))
            .expect("exclude restored error")["total"],
        6
    );
    let restored_all = store
        .query_business_page(&query("formal_memory", 0))
        .expect("all retains placeholder");
    assert_eq!(restored_all["total"], 14);
    assert_eq!(restored_all["records"][0]["record_kind"], "restore_error");

    // Model recall filters operational bodies before paging; the same records
    // remain stored and available to the human table view.
    let operational = |seq: u64, content_type: &str, dead_letter: bool| {
        let mut value = entry(
            seq,
            "system_notification",
            json!({"kind":"system_component", "channel_account_id":"runtime"}),
            json!([{"kind":"structured", "part_id":"p1", "content_type":content_type, "data":{"reason":"test"}}]),
        );
        value.inline_snapshot["direction"] = json!("internal");
        value.inline_snapshot["received_at"] = Value::Null;
        value.inline_snapshot["observed_at"] = json!("2026-08-30T08:00:00+08:00");
        value.inline_snapshot["source_proof"] = if dead_letter {
            json!({"connector_id":"beichen.response_delivery", "adapter":"beichen.runtime.outbox", "protocol":"response-outbox-v1"})
        } else {
            json!({"connector_id":"beichen.runtime.lifecycle", "adapter":"beichen.runtime", "protocol":"runtime-lifecycle-v1"})
        };
        value
    };
    let mut wrong_source = operational(18, "beichen.runtime.lifecycle.waiting", false);
    wrong_source.inline_snapshot["source_proof"]["adapter"] = json!("external.adapter");
    let mut mixed = operational(19, "beichen.runtime.lifecycle.waiting", false);
    mixed.inline_snapshot["content"]
        .as_array_mut()
        .expect("parts")
        .push(json!({"kind":"text", "part_id":"p2", "text":"Actual notification"}));
    let extra = vec![
        operational(15, "beichen.runtime.lifecycle.waiting", false),
        operational(16, "beichen.response_delivery.dead_letter", true),
        entry(
            17,
            "system_notification",
            human.clone(),
            text("A real system notification"),
        ),
        wrong_source,
        mixed,
        operational(
            20,
            "beichen.runtime.lifecycle.safe_boundary_checkpoint",
            false,
        ),
        entry(21, "tool_event", human.clone(), text("A real tool result")),
        operational(22, "beichen.runtime.lifecycle.new_notification", false),
        entry(
            23,
            "human_message",
            human,
            text("beichen.runtime.lifecycle.waiting is quoted text"),
        ),
    ];
    let added = store
        .ingest_formal_memory_page(FormalMemoryM01PageRequest {
            workspace_id: "workspace-dialogue".to_owned(),
            write_lease_id: "dialogue-ingest".to_owned(),
            source_cursor: 14,
            next_source_cursor: 23,
            source_high_watermark: 23,
            entries: extra,
            ingested_at_unix_ms: now,
        })
        .expect("ingest operational and genuine notifications");
    let model_first = store
        .query_business_for_model(&query("formal_memory", 14))
        .expect("filtered model page");
    let model_next = store
        .query_business_for_model(&query("formal_memory", 16))
        .expect("next filtered model page");
    let model_last = store
        .query_business_for_model(&query("formal_memory", 18))
        .expect("last filtered model page");
    assert_eq!(
        model_first["records"][0]["record_id"],
        added.canonical_memory_ids[2]
    );
    assert_eq!(
        model_first["records"][1]["record_id"],
        added.canonical_memory_ids[3]
    );
    assert_eq!(model_first["next_offset"], 16);
    assert_eq!(
        model_next["records"][0]["record_id"],
        added.canonical_memory_ids[4]
    );
    assert_eq!(
        model_next["records"][1]["record_id"],
        added.canonical_memory_ids[6]
    );
    assert_eq!(
        model_last["records"][0]["record_id"],
        added.canonical_memory_ids[7]
    );
    assert_eq!(
        model_last["records"][1]["record_id"],
        added.canonical_memory_ids[8]
    );
    assert_eq!(model_last["next_offset"], Value::Null);
    let all_after = store
        .query_business_page(&query("formal_memory", 14))
        .expect("human view preserved");
    assert_eq!(all_after["total"], 23);
    assert_eq!(
        all_after["records"][0]["record_id"],
        added.canonical_memory_ids[0]
    );
    let context_request = RuntimeBusinessQueryRequest {
        dataset: "formal_memory_context".to_owned(),
        activity_scope: Some("group:demo".to_owned()),
        limit: 50,
        offset: 0,
        max_output_bytes: 1_048_576,
        ..query("formal_memory", 0)
    };
    let context = store
        .query_business_for_model(&context_request)
        .expect("context excludes operational records");
    for excluded in [0, 1, 5] {
        assert!(
            !context["records"]
                .as_array()
                .expect("context records")
                .iter()
                .any(|record| record["record_id"] == added.canonical_memory_ids[excluded])
        );
    }
    assert!(
        context["records"]
            .as_array()
            .expect("context records")
            .iter()
            .any(|record| record["record_id"] == added.canonical_memory_ids[2])
    );
    let hidden_id = &added.canonical_memory_ids[0];
    let hidden_revision: i64 = inspect.query_one("SELECT revision FROM yichen_xingshi.formal_memory_records WHERE workspace_id=$1 AND canonical_memory_id=$2", &[&"workspace-dialogue", hidden_id]).expect("stored revision").get(0);
    let get = RuntimeBusinessGetRequest {
        workspace_id: "workspace-dialogue".to_owned(),
        dataset: "formal_memory".to_owned(),
        record_id: hidden_id.clone(),
        revision: hidden_revision as u64,
        byte_offset: 0,
        max_output_bytes: 32_768,
    };
    store
        .get_business_chunk(&get)
        .expect("human exact read remains available");
    assert_eq!(
        store
            .get_business_chunk_for_model(&get)
            .expect_err("model exact read excludes runtime body")
            .diagnostic_code(),
        "xingshi.formal_memory.operational_record_excluded"
    );
    let input_count: i64 = inspect.query_one("SELECT count(*) FROM yichen_xingshi.formal_memory_organizer_inputs WHERE workspace_id=$1", &[&"workspace-dialogue"]).expect("organizer unchanged").get(0);
    assert_eq!(input_count, 23);
    stable_recall_survives_backdated_arrivals(&store, now);
    explicit_recall_respects_source_paths_and_owner_workspace(&store, &mut inspect, now);
    let business = yichen_xingshi_runtime::PostgresHostBusinessBundleService::new(
        catalog.connect(&target).expect("daily source connection"),
    );
    daily_sources_exclude_operational_and_formal_audit(&store, &business, &mut inspect, now);
    drop(business);
    drop(inspect);
    drop(store);
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("stop isolated cluster");
    // Retain only isolated test files under .tmp; no live database is touched.
}

fn stable_recall_survives_backdated_arrivals(store: &PostgresXingshiFormalStore, now: u64) {
    let datasets = ["formal_memory", "formal_memory_dialogue"];
    let mut first_pages = Vec::new();
    let mut expected_pages = Vec::new();
    for dataset in datasets {
        let request = query(dataset, 0);
        first_pages.push(
            store
                .query_business_for_model_with_cursor(&request, None)
                .expect("pin snapshot"),
        );
        expected_pages.push(
            store
                .query_business_for_model_with_cursor(
                    &RuntimeBusinessQueryRequest {
                        limit: 100,
                        ..request
                    },
                    None,
                )
                .expect("snapshot expected membership"),
        );
    }
    let mut backdated = entry(
        24,
        "human_message",
        json!({"kind":"human", "channel_account_id":"user"}),
        json!([{"kind":"text", "part_id":"p1", "text":"Backdated new arrival"}]),
    );
    backdated.inline_snapshot["received_at"] = json!("2026-08-01T08:00:00+08:00");
    let ingest = FormalMemoryM01PageRequest {
        workspace_id: "workspace-dialogue".to_owned(),
        write_lease_id: "dialogue-ingest".to_owned(),
        source_cursor: 23,
        next_source_cursor: 24,
        source_high_watermark: 24,
        entries: vec![backdated],
        ingested_at_unix_ms: now,
    };
    store
        .ingest_formal_memory_page(ingest.clone())
        .expect("append backdated arrival");
    assert_eq!(
        store
            .ingest_formal_memory_page(ingest)
            .expect("exact low-sequence replay is idempotent")
            .duplicate_count,
        1
    );
    for (index, dataset) in datasets.into_iter().enumerate() {
        let request = query(dataset, 0);
        let mut page = first_pages[index].clone();
        let mut actual = Vec::new();
        loop {
            assert_eq!(page["snapshot_high_watermark"], 23);
            assert_eq!(page["restore_error_count"], 1);
            for row in page["records"].as_array().expect("records") {
                assert_eq!(row["read_dataset"], "formal_memory");
                actual.push(row["record_id"].clone());
            }
            let Some(cursor) = page["next_cursor"].as_str() else {
                break;
            };
            let mut wrong_query = request.clone();
            wrong_query.query_text = Some("different".to_owned());
            assert!(
                store
                    .query_business_for_model_with_cursor(&wrong_query, Some(cursor))
                    .is_err()
            );
            page = store
                .query_business_for_model_with_cursor(&request, Some(cursor))
                .expect("stable older page");
        }
        let expected = expected_pages[index]["records"]
            .as_array()
            .expect("expected")
            .iter()
            .map(|row| row["record_id"].clone())
            .collect::<Vec<_>>();
        assert_eq!(
            actual, expected,
            "no duplicated, omitted, or newly inserted row"
        );
        let refreshed = store
            .query_business_for_model_with_cursor(&request, None)
            .expect("explicit refresh");
        assert_eq!(refreshed["snapshot_high_watermark"], 24);
        assert_eq!(
            refreshed["records"][0]["content_preview"],
            "Backdated new arrival"
        );
        assert!(
            store
                .query_business_for_model_with_cursor(&request, Some("invalid"))
                .is_err()
        );
        assert!(
            store
                .query_business_for_model_with_cursor(&query(dataset, 2), None)
                .is_err()
        );
    }
}

fn explicit_recall_respects_source_paths_and_owner_workspace(
    store: &PostgresXingshiFormalStore,
    inspect: &mut postgres::Client,
    now: u64,
) {
    const OWNER: &str = "workspace-recall-owner";
    const OTHER: &str = "workspace-recall-other";
    let record = |seq, domain, endpoint, scope, text: &str| {
        let mut row = entry(seq, "human_message", json!({"kind":"human", "channel_account_id":"user"}),
            json!([{"kind":"text", "part_id":"p1", "text":text}]));
        row.inline_snapshot["path"] = json!({"ingress_domain":domain, "stable_endpoint":endpoint, "activity_scope":scope});
        row
    };
    let long = format!("{}historical 100%_literal", "long source content ".repeat(4_000));
    let mut owner_entries = vec![
        record(1, "yichen_native", "beichen-global", "conversation:shared", "native 100%_literal"),
        record(2, "external_channel", "qq:bot-a", "direct:shared", "QQ 100%_literal"),
        record(3, "external_channel", "qq:bot-b", "direct:shared", "same scope on a different bot 100%_literal"),
        record(4, "external_channel", "qq:bot-a", "group:shared", "different conversation 100%_literal"),
        record(5, "external_channel", "qq:bot-a", "direct:shared", "100XYZliteral is not a literal match"),
        record(6, "external_channel", "qq:bot-a", "direct:shared", &long),
    ];
    owner_entries.extend((7..=22).map(|seq| {
        record(seq, "external_channel", "qq:bot-b", "group:newer", "Newer turn unrelated to the queried phrase")
    }));
    let other_entries = vec![record(1, "external_channel", "qq:bot-a", "direct:shared", "other owner 100%_literal")];
    for (workspace, entries) in [(OWNER, owner_entries), (OTHER, other_entries)] {
        inspect.execute("INSERT INTO yichen_xingshi.formal_settings (workspace_id, enabled, timezone_name, binding_profile_id, revision, created_at_unix_ms, updated_at_unix_ms) VALUES ($1,false,'Asia/Hong_Kong',$2,1,$3,$3)", &[&workspace, &XINGSHI_FORMAL_BINDING_PROFILE_ID, &(now as i64)]).expect("recall settings");
        store.acquire_organizer_write_lease(OrganizerWriteLeaseRequest {
            workspace_id: workspace.to_owned(), lease_id: "precision-ingest".to_owned(),
            holder_id: "acceptance".to_owned(), scope: OrganizerWriteScope::FormalMemory,
            lease_duration_ms: 30_000, now_unix_ms: now,
        }).expect("recall lease");
        let high = entries.len() as u64;
        store.ingest_formal_memory_page(FormalMemoryM01PageRequest {
            workspace_id: workspace.to_owned(), write_lease_id: "precision-ingest".to_owned(),
            source_cursor: 0, next_source_cursor: high, source_high_watermark: high,
            entries, ingested_at_unix_ms: now,
        }).expect("recall entries");
    }
    // The editable memory zone does not redefine the channel that supplied it.
    assert_eq!(inspect.execute(
        "UPDATE yichen_xingshi.formal_memory_records
         SET path_json = jsonb_set(path_json, '{activity_scope}', to_jsonb('group:edited'::text)),
             payload_write_fields = ARRAY['path_json']::text[]
         WHERE workspace_id=$1 AND origin_m01_seq=2", &[&OWNER],
    ).expect("synthetic edited zone"), 1);

    let exact_path = FormalMemoryRecallSourcePath {
        ingress_domain: "external_channel".to_owned(),
        stable_endpoint: Some("qq:bot-a".to_owned()),
        activity_scope: Some("direct:shared".to_owned()),
    };
    for dataset in ["formal_memory", "formal_memory_dialogue"] {
        let request = RuntimeBusinessQueryRequest {
            workspace_id: OWNER.to_owned(), query_text: Some("100%_literal".to_owned()),
            limit: 10, ..query(dataset, 0)
        };
        let latest = RuntimeBusinessQueryRequest { query_text: None, limit: 12, ..request.clone() };
        let page = store.query_business_for_model_with_cursor(&latest, None).expect("latest twelve");
        assert_eq!(page["records"].as_array().unwrap().len(), 12);
        assert!(page["records"].as_array().unwrap().iter().all(|row| row["origin_m01_seq"].as_u64().unwrap() > 6));
        let all = store.query_business_for_model_with_cursor(&request, None).expect("all sources in one workspace");
        assert_eq!(all["records"].as_array().unwrap().iter().map(|row| row["origin_m01_seq"].as_u64().unwrap()).collect::<Vec<_>>(), vec![6, 4, 3, 2, 1]);
        assert_eq!(all["records"][4]["source_path"]["ingress_domain"], "yichen_native");
        let old = &all["records"][4];
        let record_id = old["record_id"].as_str().unwrap();
        let revision = store.resolve_business_record_revision_at_modified_time(
            OWNER, "formal_memory", record_id,
            chrono::DateTime::parse_from_rfc3339(old["modified_at"].as_str().unwrap()).unwrap().timestamp_millis() as u64,
        ).expect("old cross-source version");
        let chunk = store.get_business_chunk_for_model(&RuntimeBusinessGetRequest {
            workspace_id: OWNER.to_owned(), dataset: "formal_memory".to_owned(), record_id: record_id.to_owned(),
            revision, byte_offset: 0, max_output_bytes: 32_768,
        }).expect("read old native text found by cross-source query");
        assert!(chunk["chunk_text"].as_str().unwrap().contains("native 100%_literal"));
        let endpoint_path = FormalMemoryRecallSourcePath { activity_scope: None, ..exact_path.clone() };
        let endpoint = store.query_business_for_model_with_source_path(&request, None, Some(&endpoint_path)).expect("exact endpoint");
        assert_eq!(endpoint["records"].as_array().unwrap().iter().map(|row| row["origin_m01_seq"].as_u64().unwrap()).collect::<Vec<_>>(), vec![6, 4, 2]);
        let narrow = RuntimeBusinessQueryRequest { limit: 1, ..request.clone() };
        let page = store.query_business_for_model_with_source_path(&narrow, None, Some(&exact_path)).expect("exact path first page");
        assert_eq!(page["records"][0]["origin_m01_seq"], 6);
        assert_eq!(page["records"][0]["source_path"], serde_json::to_value(&exact_path).unwrap());
        assert_eq!(page["records"][0]["content_preview_truncated"], true);
        let cursor = page["next_cursor"].as_str().expect("exact path continuation");
        assert!(store.query_business_for_model_with_cursor(&narrow, Some(cursor)).is_err());
        assert!(store.query_business_for_model_with_source_path(&narrow, Some(cursor), Some(&endpoint_path)).is_err());
        let other = RuntimeBusinessQueryRequest { workspace_id: OTHER.to_owned(), ..narrow.clone() };
        assert!(store.query_business_for_model_with_source_path(&other, Some(cursor), Some(&exact_path)).is_err());
        let second = store.query_business_for_model_with_source_path(&narrow, Some(cursor), Some(&exact_path)).expect("exact path older page");
        assert_eq!(second["records"][0]["content_preview"], "QQ 100%_literal");
        assert!(second["next_cursor"].is_null());
        let other = store.query_business_for_model_with_source_path(&other, None, Some(&exact_path)).expect("other workspace's independent view");
        assert_eq!(other["records"][0]["content_preview"], "other owner 100%_literal");
    }
    assert_eq!(inspect.query_one("SELECT payload_storage FROM yichen_xingshi.formal_memory_records WHERE workspace_id=$1 AND origin_m01_seq=6", &[&OWNER]).expect("physical form").get::<_, &str>(0), "segmented");
}

fn daily_sources_exclude_operational_and_formal_audit(
    store: &PostgresXingshiFormalStore,
    business: &yichen_xingshi_runtime::PostgresHostBusinessBundleService,
    inspect: &mut postgres::Client,
    now: u64,
) {
    use yichen_xingshi_runtime::{ClaimPeriodRequest, FormalTaskKind};
    const WORKSPACE: &str = "workspace-daily-guard";
    inspect.execute("INSERT INTO yichen_xingshi.formal_settings (workspace_id, enabled, timezone_name, binding_profile_id, revision, created_at_unix_ms, updated_at_unix_ms) VALUES ($1,false,'Asia/Hong_Kong',$2,1,$3,$3)", &[&WORKSPACE, &XINGSHI_FORMAL_BINDING_PROFILE_ID, &(now as i64)]).expect("daily settings");
    store
        .acquire_organizer_write_lease(OrganizerWriteLeaseRequest {
            workspace_id: WORKSPACE.to_owned(),
            lease_id: "daily-guard-ingest".to_owned(),
            holder_id: "acceptance".to_owned(),
            scope: OrganizerWriteScope::FormalMemory,
            lease_duration_ms: 30_000,
            now_unix_ms: now,
        })
        .expect("daily lease");
    let operational = |seq: u64, content_type: &str| {
        let mut value = entry(
            seq,
            "system_notification",
            json!({"kind":"system_component"}),
            json!([{"kind":"structured", "part_id":"p1", "content_type":content_type, "data":{"reason":"test"}}]),
        );
        value.inline_snapshot["direction"] = json!("internal");
        value.inline_snapshot["source_proof"] = if content_type
            == "beichen.response_delivery.dead_letter"
        {
            json!({"connector_id":"beichen.response_delivery", "adapter":"beichen.runtime.outbox", "protocol":"response-outbox-v1"})
        } else {
            json!({"connector_id":"beichen.runtime.lifecycle", "adapter":"beichen.runtime", "protocol":"runtime-lifecycle-v1"})
        };
        value
    };
    let mut inputs: Vec<_> = [
        "beichen.runtime.lifecycle.waiting",
        "beichen.runtime.lifecycle.cancelled",
        "beichen.runtime.lifecycle.failed",
        "beichen.runtime.lifecycle.timed_out",
        "beichen.runtime.lifecycle.safe_boundary_checkpoint",
        "beichen.runtime.lifecycle.safe_boundary_handoff",
        "beichen.response_delivery.dead_letter",
    ]
    .iter()
    .enumerate()
    .map(|(index, kind)| operational(index as u64 + 1, kind))
    .collect();
    for (seq, category) in [
        (8, "human_message"),
        (9, "tool_event"),
        (10, "system_notification"),
    ] {
        inputs.push(entry(seq, category, json!({"kind":"human", "channel_account_id":"user"}),
            json!([{"kind":"text", "part_id":"p1", "text":"beichen.runtime.lifecycle.waiting is quoted text"}])));
    }
    let mut wrong_source = operational(11, "beichen.runtime.lifecycle.waiting");
    wrong_source.inline_snapshot["source_proof"]["adapter"] = json!("external.adapter");
    inputs.push(wrong_source);
    let mut mixed = operational(12, "beichen.runtime.lifecycle.waiting");
    mixed.inline_snapshot["content"]
        .as_array_mut()
        .expect("parts")
        .push(json!({"kind":"text", "part_id":"p2", "text":"Actual notification"}));
    inputs.push(mixed);
    inputs.push(operational(
        13,
        "beichen.runtime.lifecycle.new_notification",
    ));

    // Standard organizer input and its bound response/thought/runtime children
    // advance M01 without ever acquiring a memory or organizer-input identity.
    let job_id = format!("xjob_{}", "a".repeat(32));
    inputs.extend(formal_audit_chain(14, &job_id));
    let archive_reasoning_source = inputs.iter().find(|entry| entry.origin_m01_seq == 16)
        .cloned().expect("the exact audit reasoning source");
    let archive_first_source = inputs.iter().find(|entry| entry.origin_m01_seq == 14)
        .cloned().expect("the first audit source is not a copy candidate");
    let archive_final_source = inputs.iter().find(|entry| entry.origin_m01_seq == 15)
        .cloned().expect("the final expression is not a copy candidate");
    let ingested = store
        .ingest_formal_memory_page(FormalMemoryM01PageRequest {
            workspace_id: WORKSPACE.to_owned(),
            write_lease_id: "daily-guard-ingest".to_owned(),
            source_cursor: 0,
            next_source_cursor: 18,
            source_high_watermark: 18,
            entries: inputs,
            ingested_at_unix_ms: now,
        })
        .expect("daily sources and standard audit chain ingest");
    assert_eq!(ingested.canonical_memory_ids.len(), 13);
    assert_eq!(inspect.query_one("SELECT count(*) FROM yichen_xingshi.formal_memory_m01_origins WHERE workspace_id=$1 AND destination_kind='audit_only' AND memory_id IS NULL", &[&WORKSPACE]).expect("audit origins").get::<_, i64>(0), 5);
    let audit_readback = store.audit_only_consumption_readback(WORKSPACE, &archive_reasoning_source)
        .expect("same-origin audit consumption query").expect("the committed reasoning origin");
    assert_eq!(audit_readback.origin_m01_seq, 16);
    assert_eq!(audit_readback.information_id, archive_reasoning_source.information_id);
    assert_eq!(audit_readback.journal_content_hash, archive_reasoning_source.journal_content_hash);
    assert_eq!(audit_readback.audit_job_id, job_id);
    assert_eq!(audit_readback.highest_contiguous_origin_m01_seq, 18);
    assert_eq!(store.audit_only_consumption_readback(WORKSPACE, &archive_reasoning_source).unwrap(), Some(audit_readback));
    assert!(store.audit_only_consumption_readback("workspace-other", &archive_reasoning_source).unwrap().is_none());
    for excluded in [&archive_first_source, &archive_final_source] {
        assert!(store.audit_only_consumption_readback(WORKSPACE, excluded).unwrap().is_none());
    }
    for field in ["seq", "final_hash", "journal_hash"] {
        let mut wrong = archive_reasoning_source.clone();
        match field {
            "seq" => wrong.origin_m01_seq += 1,
            "final_hash" => { wrong.final_hash = "f".repeat(64); wrong.inline_snapshot["final_hash"] = json!(wrong.final_hash); }
            _ => wrong.journal_content_hash = "e".repeat(64),
        }
        assert!(store.audit_only_consumption_readback(WORKSPACE, &wrong).is_err());
    }
    assert!(store.formal_memory_recovery_readback(WORKSPACE, &archive_reasoning_source.information_id,
        &archive_reasoning_source.final_hash).unwrap().is_none(), "audit receipt never widens formal recovery");
    let claim_request = |id: &str, kind, period: &str| {
        let (date, days) = if kind == FormalTaskKind::WeeklyJournal {
            assert_eq!(period, "2026-W35");
            ("2026-08-24", 7)
        } else {
            (period, 1)
        };
        let start = chrono::DateTime::parse_from_rfc3339(&format!("{date}T00:00:00+08:00"))
            .expect("fixture Hong Kong midnight")
            .timestamp_millis() as u64;
        let end = start + days * 86_400_000;
        ClaimPeriodRequest {
                source_selection: None,
                run_id: id.to_owned(),
                job_id: format!("job-{id}"),
                workspace_id: WORKSPACE.to_owned(),
                task_kind: kind,
                period_key: period.to_owned(),
                trigger_kind: "manual".to_owned(),
                timezone_name: "Asia/Hong_Kong".to_owned(),
                window_start_unix_ms: start,
                window_end_exclusive_unix_ms: end,
                graph_id: "guard-graph".to_owned(),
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
    let claim = |id, kind, period| store.claim_period(claim_request(id, kind, period))
        .expect("claim initial manual source").run;
    let sequences = |bundle: &yichen_xingshi_runtime::FormalMemoryBundleReceipt| {
        bundle
            .organizer_input_manifest
            .members
            .iter()
            .map(|member| member.organizer_input_seq)
            .collect::<Vec<_>>()
    };
    let event = claim("guard-event", FormalTaskKind::DailyEvent, "2026-08-30");
    let cognition = claim(
        "guard-cognition",
        FormalTaskKind::DailyCognitionAndTemporaryKnowledge,
        "2026-08-30",
    );
    let relationship = claim(
        "guard-relationship",
        FormalTaskKind::DailyRelationshipAndOrganization,
        "2026-08-30",
    );
    for run in [&event, &cognition, &relationship] {
        let bundle = business
            .freeze_formal_memory_source_bundle(&run.run_id)
            .expect("daily freeze");
        assert_eq!(sequences(&bundle), (8..=13).collect::<Vec<_>>());
        assert_eq!(bundle.organizer_input_manifest.m01_cutoff_seq, 18);
        assert_eq!(
            bundle.organizer_input_manifest.organizer_input_cutoff_seq,
            13
        );
        assert_eq!(
            business
                .freeze_formal_memory_source_bundle(&run.run_id)
                .expect("frozen retry"),
            bundle
        );
    }
    let reflection = store
        .freeze_daily_self_reflection_evidence(
            WORKSPACE,
            &cognition.run_id,
            1,
            cognition.window_start_unix_ms,
            cognition.window_start_unix_ms,
            cognition.window_end_exclusive_unix_ms,
        )
        .expect("reflection excludes same source classes");
    assert_eq!(
        reflection
            .records
            .iter()
            .map(|record| record.origin_m01_seq)
            .collect::<Vec<_>>(),
        (8..=13).collect::<Vec<_>>()
    );
    let week = claim("guard-week", FormalTaskKind::WeeklyJournal, "2026-W35");
    let weekly = business
        .freeze_formal_memory_source_bundle(&week.run_id)
        .expect("weekly scope unchanged");
    assert_eq!(sequences(&weekly), (1..=13).collect::<Vec<_>>());

    // A completed daily activation consumes only its exact members. This is
    // an explicit source-reader fixture, not a formal/queue success receipt.
    // Other lanes keep independent eligibility; excluded tails are not backlog.
    inspect.execute("INSERT INTO yichen_xingshi.formal_run_source_activations(run_id,workspace_id,task_kind,period_key,status,manifest_sha256,m01_cutoff_seq,organizer_input_cutoff_seq,activated_at_unix_ms) SELECT run_id,workspace_id,task_kind,period_key,'completed',manifest_sha256,m01_cutoff_seq,organizer_input_cutoff_seq,$2 FROM yichen_xingshi.formal_run_input_manifests WHERE run_id=$1", &[&event.run_id, &(now as i64)]).expect("activation fixture");
    inspect.execute("INSERT INTO yichen_xingshi.formal_run_input_consumptions(workspace_id,period_kind,organizer_input_seq,run_id,disposition,consumed_at_unix_ms) SELECT $2,'daily_event',organizer_input_seq,run_id,'consumed',$3 FROM yichen_xingshi.formal_run_input_manifest_members WHERE run_id=$1", &[&event.run_id, &WORKSPACE, &(now as i64)]).expect("event consumption fixture");
    store
        .ingest_formal_memory_page(FormalMemoryM01PageRequest {
            workspace_id: WORKSPACE.to_owned(),
            write_lease_id: "daily-guard-ingest".to_owned(),
            source_cursor: 18,
            next_source_cursor: 19,
            source_high_watermark: 19,
            entries: vec![operational(19, "beichen.runtime.lifecycle.waiting")],
            ingested_at_unix_ms: now,
        })
        .expect("operational-only tail");
    let next_event = claim_scheduled_after_manual_in_flight(store, inspect,
        claim_request("guard-next-event", FormalTaskKind::DailyEvent, "2026-08-31"));
    let empty = business
        .freeze_formal_memory_source_bundle(&next_event.run_id)
        .expect("empty eligible source");
    assert!(empty.organizer_input_manifest.members.is_empty());
    assert_eq!(empty.organizer_input_manifest.m01_cutoff_seq, 19);
    assert_eq!(
        empty.organizer_input_manifest.organizer_input_cutoff_seq,
        14
    );
    let next_cognition = claim_scheduled_after_manual_in_flight(store, inspect,
        claim_request("guard-next-cognition", FormalTaskKind::DailyCognitionAndTemporaryKnowledge, "2026-08-31"));
    assert_eq!(
        sequences(
            &business
                .freeze_formal_memory_source_bundle(&next_cognition.run_id)
                .expect("independent cognition lane")
        ),
        (8..=13).collect::<Vec<_>>()
    );
    assert_eq!(
        business
            .freeze_formal_memory_source_bundle(&week.run_id)
            .expect("already frozen sources retain their original membership"),
        weekly
    );
    // Reproduce a valid daily manifest frozen before this read-side policy.
    // Manifest hashes deliberately do not depend on task/run identifiers.
    let in_flight = claim_scheduled_after_manual_in_flight(store, inspect,
        claim_request("guard-in-flight", FormalTaskKind::DailyRelationshipAndOrganization, "2026-09-01"));
    inspect.execute("INSERT INTO yichen_xingshi.formal_run_input_manifests(run_id,workspace_id,task_kind,period_key,source_kind,m01_cutoff_seq,organizer_input_cutoff_seq,selection_rule_version,member_count,manifest_sha256,last_organizer_input_seq,last_memory_id,last_memory_revision,created_at_unix_ms) SELECT $2,workspace_id,'daily_relationship_and_organization','2026-09-01',source_kind,m01_cutoff_seq,organizer_input_cutoff_seq,selection_rule_version,member_count,manifest_sha256,last_organizer_input_seq,last_memory_id,last_memory_revision,created_at_unix_ms FROM yichen_xingshi.formal_run_input_manifests WHERE run_id=$1", &[&week.run_id, &in_flight.run_id]).expect("pre-policy manifest fixture");
    inspect.execute("INSERT INTO yichen_xingshi.formal_run_input_manifest_members(run_id,organizer_input_seq,canonical_memory_id,memory_revision,origin_kind,origin_m01_seq,organizer_input_sha256,member_sha256) SELECT $2,organizer_input_seq,canonical_memory_id,memory_revision,origin_kind,origin_m01_seq,organizer_input_sha256,member_sha256 FROM yichen_xingshi.formal_run_input_manifest_members WHERE run_id=$1", &[&week.run_id, &in_flight.run_id]).expect("pre-policy members");
    let preserved = business
        .freeze_formal_memory_source_bundle(&in_flight.run_id)
        .expect("in-flight daily manifest must not be filtered anew");
    assert_eq!(
        preserved.organizer_input_manifest,
        weekly.organizer_input_manifest
    );
    assert_eq!(
        inspect
            .query_one(
                "SELECT count(*) FROM yichen_xingshi.formal_memory_records WHERE workspace_id=$1",
                &[&WORKSPACE]
            )
            .expect("no storage deletion")
            .get::<_, i64>(0),
        14
    );
}

fn claim_scheduled_after_manual_in_flight(
    store: &PostgresXingshiFormalStore,
    inspect: &mut postgres::Client,
    mut request: yichen_xingshi_runtime::ClaimPeriodRequest,
) -> yichen_xingshi_runtime::FormalRunRecord {
    let counts = |client: &mut postgres::Client| {
        let row = client.query_one(
            "SELECT (SELECT count(*) FROM yichen_xingshi.formal_runs WHERE workspace_id=$1),
                    (SELECT count(*) FROM yichen_xingshi.formal_period_heads WHERE workspace_id=$1)",
            &[&request.workspace_id],
        ).expect("claim ownership counts");
        (row.get::<_, i64>(0), row.get::<_, i64>(1))
    };
    let before = counts(inspect);
    assert!(store.get_run(&request.run_id).unwrap().is_none());
    let rejected = store.claim_period(request.clone()).expect_err("manual cannot overlap an unfinished lane");
    assert_eq!(rejected.diagnostic_code(), "xingshi.manual.in_flight");
    assert_eq!(counts(inspect), before, "rejected manual claim writes no run or head");
    assert!(store.get_run(&request.run_id).unwrap().is_none());

    // These historical, closed-period runs test source freezing, not manual
    // execution. Scheduled closures use their own admission contract; the
    // earlier runs and explicit consumption fixtures are not forged successes.
    request.trigger_kind = "scheduled".to_owned();
    let run = store.claim_period(request).expect("scheduled closed-period source freeze").run;
    assert_eq!(run.trigger_kind, "scheduled");
    run
}
