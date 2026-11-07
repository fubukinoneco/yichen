//! Isolated ordinary-journal reference contract; no formal run or model call.

use std::{fs, path::PathBuf};

use serde_json::{Value, json};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_xingshi_runtime::{
    BusinessMutationRequest, PostgresXingshiFormalStore, XingshiFormalErrorKind,
    xingshi_formal_migration_set,
};

const WORKSPACE: &str = "ordinary-journal-source-refs";

fn request(dataset: &str, action: &str, payload: Option<Value>) -> BusinessMutationRequest {
    BusinessMutationRequest {
        dataset: dataset.into(), action: action.into(), record_id: None, person_id: None,
        expected_revision: None, expected_modified_at_unix_ms: None, payload,
        reason: "isolated ordinary reference contract".into(), source_refs: Vec::new(),
    }
}

fn formal_state(client: &mut postgres::Client) -> Vec<Value> {
    ["formal_memory_m01_watermarks", "formal_memory_organizer_commit_heads", "formal_period_heads"]
        .iter().map(|table| {
            client.query_one(&format!(
                "SELECT COALESCE(jsonb_agg(to_jsonb(t) ORDER BY to_jsonb(t)::text), '[]'::jsonb)
                 FROM yichen_xingshi.{table} t WHERE workspace_id=$1"
            ), &[&WORKSPACE]).expect("formal state snapshot").get(0)
        }).collect()
}

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME; creates a fresh isolated PostgreSQL cluster"]
fn journal_empty_sources_replace_and_preserve_formal_state() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME")
        .expect("YICHEN_POSTGRES_RUNTIME")).canonicalize().expect("runtime");
    let root = std::env::temp_dir().join(format!("yichen-journal-refs-{}", std::process::id()));
    fs::create_dir(&root).expect("fresh fixture only; never overwrite a prior failure");
    let root = root.canonicalize().expect("fixture root");
    println!("fixture={}", root.display());
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("e".repeat(64)).expect("synthetic credential");
    PostgresClusterInitializer::new(&runtime, &cluster).expect("initializer")
        .initialize(&credential).expect("cluster initialization");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("isolated cluster start");
    let catalog = manager.database_catalog().expect("catalog");
    let key = WorkspaceDatabaseKey::new("e".repeat(32)).expect("database key");
    let target = DatabaseTarget::workspace(&key);
    catalog.ensure_workspace_database(&key).expect("database");
    catalog.apply_migrations(&target, &xingshi_formal_migration_set().expect("migrations"))
        .expect("current migrations");
    let store = PostgresXingshiFormalStore::new(catalog.connect(&target).expect("store"));
    let mut inspect = catalog.connect(&target).expect("inspect");
    // A nonempty existing watermark proves ordinary writes do not reset it either.
    inspect.execute("INSERT INTO yichen_xingshi.formal_memory_m01_watermarks
        (workspace_id,highest_contiguous_origin_m01_seq,updated_at_unix_ms) VALUES($1,7,1000)",
        &[&WORKSPACE]).expect("watermark fixture");
    inspect.execute("INSERT INTO yichen_xingshi.formal_memory_organizer_commit_heads
        (workspace_id,highest_contiguous_organizer_input_seq,updated_at_unix_ms) VALUES($1,9,1000)",
        &[&WORKSPACE]).expect("organizer head fixture");
    inspect.execute("INSERT INTO yichen_xingshi.formal_runs
        (run_id,job_id,workspace_id,task_kind,period_key,generation,
         supersedes_run_id,supersession_kind,trigger_kind,status,timezone_name,
         window_start_unix_ms,window_end_exclusive_unix_ms,graph_id,graph_hash,
         binding_version,prompt_bundle_hash,output_contract_version,route_json,
         source_manifest_sha256,source_fingerprint_sha256,error_code,revision,
         created_at_unix_ms,updated_at_unix_ms)
        VALUES('ordinary-refs-formal-run','ordinary-refs-formal-job',$1,'weekly_journal',
         '2026-W34',1,NULL,NULL,'manual','completed','Asia/Hong_Kong',1000,2000,
         'synthetic-graph',repeat('a',64),1,repeat('b',64),1,'{}'::jsonb,
         NULL,NULL,NULL,1,1000,2000)", &[&WORKSPACE]).expect("legal formal run fixture");
    inspect.execute("INSERT INTO yichen_xingshi.formal_period_heads
        (workspace_id,task_kind,period_key,head_run_id,head_generation,revision,updated_at_unix_ms)
        VALUES($1,'weekly_journal','2026-W34','ordinary-refs-formal-run',1,1,2000)",
        &[&WORKSPACE]).expect("nonempty period head fixture");
    let before = formal_state(&mut inspect);
    assert!(before.iter().all(|rows| rows.as_array().is_some_and(|rows| !rows.is_empty())));
    for (dataset, start, end) in [
        ("weekly_journals", "2026-08-24", "2026-08-30"),
        ("monthly_journals", "2026-08-01", "2026-08-31"),
        ("yearly_journals", "2026-01-01", "2026-12-31"),
    ] {
        let mut payload = json!({"title":"ordinary note", "content":"synthetic journal",
            "period_start":start, "period_end":end});
        if dataset == "monthly_journals" {
            payload["last_month_plan_review"] = json!("synthetic review");
            payload["new_month_plan"] = json!("synthetic plan");
        }
        let create = request(dataset, "create", Some(payload.clone()));
        let create_id = format!("{dataset}-create");
        let created = store.mutate_business(WORKSPACE, &create_id, &create).expect("empty-source create");
        assert_eq!(store.mutate_business(WORKSPACE, &create_id, &create).expect("create replay"), created);
        let sql = format!("SELECT source_refs_json,origin_run_id FROM yichen_xingshi.{dataset}
                           WHERE workspace_id=$1 AND journal_id=$2");
        let row = inspect.query_one(&sql, &[&WORKSPACE, &created.record_id]).expect("created row");
        assert_eq!(row.get::<_, Value>(0), json!([]));
        assert!(row.get::<_, Option<String>>(1).is_none());
        assert_eq!(formal_state(&mut inspect), before);

        let mut update = request(dataset, "update", Some(payload.clone()));
        update.record_id = Some(created.record_id.clone());
        update.expected_modified_at_unix_ms = created.revision;
        update.source_refs = vec!["acceptance:old-source".into()];
        let with_source = store.mutate_business(WORKSPACE, &format!("{dataset}-set-source"), &update)
            .expect("nonempty source update");
        assert_eq!(inspect.query_one(&sql, &[&WORKSPACE, &created.record_id]).unwrap()
            .get::<_, Value>(0), json!(["acceptance:old-source"]));
        assert_eq!(formal_state(&mut inspect), before);
        update.expected_modified_at_unix_ms = with_source.revision;
        update.source_refs.clear();
        update.payload.as_mut().unwrap()["content"] = json!("replacement without inherited sources");
        let clear_id = format!("{dataset}-clear-source");
        let cleared = store.mutate_business(WORKSPACE, &clear_id, &update).expect("explicit empty replaces sources");
        assert_eq!(store.mutate_business(WORKSPACE, &clear_id, &update).expect("update replay"), cleared);
        assert_eq!(inspect.query_one(&sql, &[&WORKSPACE, &created.record_id]).unwrap().get::<_, Value>(0), json!([]));
        assert_eq!(formal_state(&mut inspect), before);
        assert_eq!(store.mutate_business(WORKSPACE, &format!("{dataset}-stale"), &update)
            .expect_err("stale token").kind(), XingshiFormalErrorKind::Conflict);

        let mut delete = request(dataset, "delete", None);
        delete.record_id = Some(created.record_id.clone());
        delete.expected_modified_at_unix_ms = cleared.revision;
        let delete_id = format!("{dataset}-delete");
        let deleted = store.mutate_business(WORKSPACE, &delete_id, &delete).expect("empty-source delete");
        assert_eq!(deleted.disposition, "deleted");
        assert_eq!(store.mutate_business(WORKSPACE, &delete_id, &delete).expect("delete replay"), deleted);
        assert!(inspect.query_opt(&sql, &[&WORKSPACE, &created.record_id]).unwrap().is_none());
        assert_eq!(formal_state(&mut inspect), before);
    }
    let receipts: i64 = inspect.query_one("SELECT count(*) FROM yichen_xingshi.business_mutation_receipts
        WHERE workspace_id=$1", &[&WORKSPACE]).expect("receipts").get(0);
    assert_eq!(receipts, 12, "four durable mutations per dataset; replay/rejection adds none");
    drop(inspect);
    drop(store);
    drop(catalog);
    manager.stop(StopReason::ApplicationShutdown).expect("stop owned cluster");
    println!("journal_datasets=3 durable_mutations=12 empty_create_update_delete=true formal_state_unchanged=true");
    // Retain this owned fixture alongside evidence until the batch is reconciled.
}
