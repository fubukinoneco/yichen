//! Opt-in, isolated PostgreSQL acceptance for direct upper-cognition mutation.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::json;
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, MigrationSet, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_xingshi_runtime::{
    BusinessMutationRequest, PostgresXingshiFormalStore, RuntimeBusinessGetRequest,
    RuntimeBusinessQueryRequest, STRANGER_GROUP_ID, XingshiFormalErrorKind,
    XINGSHI_FORMAL_DATABASE_MIGRATION_VERSION, xingshi_formal_migration_set,
};

static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);
const WORKSPACE_ID: &str = "workspace-business-mutation";

#[path = "fixtures/relationship_delete_acceptance.rs"]
mod relationship_delete_acceptance;
#[path = "fixtures/self_identity_acceptance.rs"]
mod self_identity_acceptance;

fn request(
    dataset: &str,
    action: &str,
    record_id: Option<&str>,
    expected_revision: Option<u64>,
    payload: Option<serde_json::Value>,
) -> BusinessMutationRequest {
    BusinessMutationRequest {
        dataset: dataset.to_owned(),
        action: action.to_owned(),
        record_id: record_id.map(str::to_owned),
        person_id: None,
        expected_revision,
        expected_modified_at_unix_ms: None,
        payload,
        reason: "isolated acceptance mutation".to_owned(),
        source_refs: vec![
            "acceptance:source-b".to_owned(),
            "acceptance:source-a".to_owned(),
        ],
    }
}

fn event_payload(summary: &str) -> serde_json::Value {
    json!({
        "summary": summary,
        "notes": "acceptance notes",
        "score": 50,
        "occurred_week": "2026-W35"
    })
}

#[test]
#[ignore = "requires YICHEN_POSTGRES_RUNTIME and creates an isolated temporary PostgreSQL cluster"]
fn business_mutation_acceptance_proves_idempotency_cas_formal_isolation_and_backup_receipts() {
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME")
            .expect("YICHEN_POSTGRES_RUNTIME is required for this opt-in acceptance test"),
    )
    .canonicalize()
    .expect("PostgreSQL runtime path");
    let root = std::env::temp_dir().join(format!(
        "yichen-business-mutation-{}-{}",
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
        .expect("initialize cluster");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start isolated cluster");
    let catalog = manager.database_catalog().expect("catalog");
    let key = WorkspaceDatabaseKey::new("d".repeat(32)).expect("database key");
    let target = DatabaseTarget::workspace(&key);
    catalog.ensure_workspace_database(&key).expect("database");
    let current = xingshi_formal_migration_set().expect("formal migrations");
    let v2 = MigrationSet::new(current.module().clone(), current.migrations()[..2].to_vec()).expect("v2 migrations");
    catalog.apply_migrations(&target, &v2).expect("fresh v1 through v2");
    let upgraded = catalog.apply_migrations(&target, &current).expect("upgrade v2 without changing v1/v2 checksums");
    assert_eq!(upgraded.previous_version, 2);
    assert_eq!(upgraded.applied_versions, (3..=XINGSHI_FORMAL_DATABASE_MIGRATION_VERSION).collect::<Vec<_>>());

    let store = PostgresXingshiFormalStore::new(catalog.connect(&target).expect("store"));
    let mut inspect = catalog.connect(&target).expect("inspect");

    let create = request(
        "event_records",
        "create",
        None,
        None,
        Some(event_payload("direct event")),
    );
    let created = store
        .mutate_business(WORKSPACE_ID, "gateway-event-create", &create)
        .expect("create direct event");
    assert_eq!(created.disposition, "created");
    let created_revision = created.revision.expect("created modification token");
    assert!(created_revision > 1_000_000_000_000);
    assert!(created.record_id.starts_with("direct:event:"));
    assert_eq!(store.get_business_mutation_receipt(WORKSPACE_ID, "gateway-event-create")
        .expect("exact original receipt read"), Some(created.clone()));
    assert!(store.get_business_mutation_receipt("other-workspace", "gateway-event-create")
        .expect("foreign workspace reveals nothing").is_none());
    assert!(store.get_business_mutation_receipt(WORKSPACE_ID, "not-observed-mutation")
        .expect("missing receipt remains missing").is_none());
    let mut reordered_create = create.clone();
    reordered_create.source_refs.reverse();
    assert_eq!(
        store
            .mutate_business(WORKSPACE_ID, "gateway-event-create", &reordered_create,)
            .expect("idempotent replay"),
        created
    );

    let mut update = request(
        "event_records",
        "update",
        Some(&created.record_id),
        None,
        Some(event_payload("updated direct event")),
    );
    update.expected_modified_at_unix_ms = Some(created_revision);
    update.source_refs = vec!["acceptance:event-update-source".to_owned()];
    inspect.execute("INSERT INTO yichen_xingshi.restore_row_errors
        (workspace_id,table_name,target_key_sha256,target_key_json,source_row_key,source_kind,source_id,
         operation,error_code,source_row_json,created_at_unix_ms,updated_at_unix_ms)
        VALUES($1,'event_records',repeat('a',64),jsonb_build_object('record_id',$2::text),$2,
               'baseline','isolated-source','snapshot','isolated.restore_error','{}',1000,1000)",
        &[&WORKSPACE_ID, &created.record_id]).unwrap();
    assert_eq!(store.mutate_business(WORKSPACE_ID, "gateway-recovery-bypass", &update)
        .unwrap_err().diagnostic_code(), "xingshi.business.restore_error_requires_recovery");
    inspect.execute("DELETE FROM yichen_xingshi.restore_row_errors WHERE workspace_id=$1
        AND table_name='event_records' AND target_key_sha256=repeat('a',64)", &[&WORKSPACE_ID]).unwrap();
    let updated = store
        .mutate_business(WORKSPACE_ID, "gateway-event-update", &update)
        .expect("update event");
    let updated_revision = updated.revision.expect("updated modification token");
    assert!(updated_revision > created_revision);
    assert_eq!(
        store
            .mutate_business(WORKSPACE_ID, "gateway-event-update", &update)
            .expect("modified-time idempotent replay"),
        updated
    );
    store
        .get_business_chunk(&RuntimeBusinessGetRequest {
            workspace_id: WORKSPACE_ID.to_owned(),
            dataset: "event_records".to_owned(),
            record_id: created.record_id.clone(),
            revision: updated_revision,
            byte_offset: 0,
            max_output_bytes: 32_768,
        })
        .expect("read direct event through the public business reader");
    let event_source_refs: serde_json::Value = inspect
        .query_one(
            "SELECT source_refs_json FROM yichen_xingshi.event_records
             WHERE workspace_id=$1 AND record_id=$2",
            &[&WORKSPACE_ID, &created.record_id],
        )
        .expect("updated event source refs")
        .get(0);
    assert_eq!(event_source_refs, json!(["acceptance:event-update-source"]));
    assert_eq!(
        store
            .mutate_business(WORKSPACE_ID, "gateway-event-stale", &{
                let mut request = request(
                    "event_records",
                    "update",
                    Some(&created.record_id),
                    None,
                    Some(event_payload("stale")),
                );
                request.expected_modified_at_unix_ms = Some(created_revision);
                request
            },)
            .expect_err("stale CAS")
            .kind(),
        XingshiFormalErrorKind::Conflict
    );
    let direct_deleted = store
        .mutate_business(WORKSPACE_ID, "gateway-event-delete", &{
            let mut request = request(
                "event_records",
                "delete",
                Some(&created.record_id),
                None,
                None,
            );
            request.expected_modified_at_unix_ms = Some(updated_revision);
            request
        })
        .expect("delete receipt-proven direct event");
    assert_eq!(direct_deleted.revision, None);

    inspect
        .execute(
            "INSERT INTO yichen_xingshi.formal_runs
                (run_id,job_id,workspace_id,task_kind,period_key,generation,
                 supersedes_run_id,supersession_kind,trigger_kind,status,timezone_name,
                 window_start_unix_ms,window_end_exclusive_unix_ms,graph_id,graph_hash,
                 binding_version,prompt_bundle_hash,output_contract_version,route_json,
                 source_manifest_sha256,source_fingerprint_sha256,error_code,revision,
                 created_at_unix_ms,updated_at_unix_ms)
             VALUES('formal-run-acceptance','formal-job-acceptance',$1,'weekly_journal',
                    '2026-W35',1,NULL,NULL,'manual','completed','Asia/Hong_Kong',
                    1000,2000,'graph',repeat('a',64),1,repeat('b',64),1,'{}'::jsonb,
                    NULL,NULL,NULL,1,1000,2000)",
            &[&WORKSPACE_ID],
        )
        .expect("seed formal run");
    inspect
        .execute(
            "INSERT INTO yichen_xingshi.event_records
                (workspace_id,record_id,summary,notes,score,occurred_week,source_refs_json,
                 origin_run_id,origin_step_id,origin_item_index,revision,
                 created_at_unix_ms,updated_at_unix_ms,start_memory_ref,cutoff_date,
                 experienced_start_unix_ms,experienced_end_unix_ms)
             VALUES($1,'formal-event','formal event',NULL,50,'2026-W35',
                    '[\"acceptance:formal-event\"]'::jsonb,
                    'formal-run-acceptance','formal-step',0,1,1000,1000,NULL,NULL,NULL,NULL)",
            &[&WORKSPACE_ID],
        )
        .expect("seed formal event");
    let formal_delete = request(
        "event_records",
        "delete",
        Some("formal-event"),
        Some(1),
        None,
    );
    assert_eq!(store.mutate_business(WORKSPACE_ID, "gateway-formal-delete", &formal_delete)
        .expect("formal provenance does not prevent an authorized business delete").disposition, "deleted");
    assert_eq!(store.mutate_business(WORKSPACE_ID, "gateway-formal-delete", &formal_delete)
        .expect("a deleted formal row still replays its original receipt").disposition, "deleted");
    let before: serde_json::Value = inspect.query_one(
        "SELECT before_row_json FROM yichen_xingshi.business_mutation_receipts
         WHERE workspace_id=$1 AND mutation_id='gateway-formal-delete'", &[&WORKSPACE_ID],
    ).unwrap().get(0);
    assert_eq!(before["origin_run_id"], "formal-run-acceptance");
    assert_eq!(before["summary"], "formal event");
    inspect
        .execute(
            "INSERT INTO yichen_xingshi.weekly_journals
                (workspace_id,journal_id,title,content,week_start,week_end,source_refs_json,
                 origin_run_id,origin_step_id,revision,created_at_unix_ms,updated_at_unix_ms)
             VALUES($1,'formal-weekly','formal weekly','formal content','2026-08-24',
                    '2026-08-30','[]'::jsonb,'formal-run-acceptance','journal-step',1,1000,1000)",
            &[&WORKSPACE_ID],
        )
        .expect("seed formal journal");
    assert_eq!(
        store
            .mutate_business(
                WORKSPACE_ID,
                "gateway-formal-journal-delete",
                &request(
                    "weekly_journals",
                    "delete",
                    Some("formal-weekly"),
                    Some(1),
                    None,
                ),
            )
            .expect("formal journal is an authorized mutable business result")
            .disposition,
        "deleted"
    );

    let journal = store
        .mutate_business(
            WORKSPACE_ID,
            "gateway-weekly-create",
            &request(
                "weekly_journals",
                "create",
                None,
                None,
                Some(json!({
                    "title": "direct note",
                    "content": "not a formal predecessor",
                    "period_start": "2026-08-24",
                    "period_end": "2026-08-30"
                })),
            ),
        )
        .expect("create direct weekly journal");
    let mut journal_update = request(
        "weekly_journals",
        "update",
        Some(&journal.record_id),
        None,
        Some(json!({
            "title": "updated direct note",
            "content": "updated direct journal content",
            "period_start": "2026-08-24",
            "period_end": "2026-08-30"
        })),
    );
    journal_update.expected_modified_at_unix_ms = journal.revision;
    journal_update.source_refs = vec!["acceptance:journal-update-source".to_owned()];
    store
        .mutate_business(WORKSPACE_ID, "gateway-weekly-update", &journal_update)
        .expect("update direct weekly journal");
    let journal_source_refs: serde_json::Value = inspect
        .query_one(
            "SELECT source_refs_json FROM yichen_xingshi.weekly_journals
             WHERE workspace_id=$1 AND journal_id=$2",
            &[&WORKSPACE_ID, &journal.record_id],
        )
        .expect("updated journal source refs")
        .get(0);
    assert_eq!(
        journal_source_refs,
        json!(["acceptance:journal-update-source"])
    );
    let origin: Option<String> = inspect
        .query_one(
            "SELECT origin_run_id FROM yichen_xingshi.weekly_journals
             WHERE workspace_id=$1 AND journal_id=$2",
            &[&WORKSPACE_ID, &journal.record_id],
        )
        .expect("direct journal")
        .get(0);
    assert_eq!(origin, None);
    let formal_predecessor_count: i64 = inspect
        .query_one(
            "SELECT count(*) FROM yichen_xingshi.weekly_journals journal
             JOIN yichen_xingshi.formal_period_heads head
               ON head.workspace_id=journal.workspace_id
              AND head.head_run_id=journal.origin_run_id
             WHERE journal.workspace_id=$1 AND journal.journal_id=$2",
            &[&WORKSPACE_ID, &journal.record_id],
        )
        .expect("formal predecessor query")
        .get(0);
    assert_eq!(formal_predecessor_count, 0);

    inspect
        .execute(
            "INSERT INTO yichen_xingshi.relationship_person_identity_registry
                (workspace_id,person_id,identity_kind,lifecycle_status,created_at_unix_ms)
             VALUES($1,'PID_ACCEPTANCE','current','active',1000)",
            &[&WORKSPACE_ID],
        )
        .expect("person identity");
    inspect
        .execute(
            "INSERT INTO yichen_xingshi.relationship_records
                (workspace_id,record_id,occurred_week,source_refs_json,origin_run_id,
                 origin_step_id,origin_item_index,revision,created_at_unix_ms,
                 updated_at_unix_ms,person_id,
                 objective_identity_attributes_json,channel_identity_index_json,
                 objective_relationships_json,subjective_relationships_json,
                 subjective_affinity,knowledge_and_experiences_json,long_term_summary,
                 temporary_notes,person_relationships_json,creation_provenance_kind,
                 creation_bootstrap_ref)
             VALUES($1,'person-acceptance','2026-W35','[\"acceptance:relationship\"]'::jsonb,
                    'formal-run-acceptance','relationship-step',0,1,1000,1000,
                    'PID_ACCEPTANCE','{\"real_name\":\"验收人物\",\"account_name\":\"原账户\"}'::jsonb,
                    '{\"qq:acceptance\":\"10001\"}'::jsonb,'[]'::jsonb,'[]'::jsonb,
                    0,'[]'::jsonb,'验收人物是当前业务修改测试中的已确认联系人。',NULL,
                    '[]'::jsonb,'formal_run',NULL)",
            &[&WORKSPACE_ID],
        )
        .expect("relationship row");
    inspect
        .execute(
            "INSERT INTO yichen_xingshi.relationship_account_bindings
                (workspace_id,account_key,account_value,record_id,person_id,
                 created_at_unix_ms,updated_at_unix_ms)
             VALUES($1,'qq:acceptance','10001','person-acceptance','PID_ACCEPTANCE',1000,1000)",
            &[&WORKSPACE_ID],
        )
        .expect("relationship account binding");
    inspect
        .execute(
            "INSERT INTO yichen_xingshi.relationship_person_identity_registry
                (workspace_id,person_id,identity_kind,lifecycle_status,created_at_unix_ms)
             VALUES($1,'PID_ACCEPTANCE_TARGET','current','active',1000)",
            &[&WORKSPACE_ID],
        )
        .expect("target person identity");
    inspect
        .execute(
            "INSERT INTO yichen_xingshi.relationship_records
                (workspace_id,record_id,occurred_week,source_refs_json,origin_run_id,
                 origin_step_id,origin_item_index,revision,created_at_unix_ms,
                 updated_at_unix_ms,person_id,
                 objective_identity_attributes_json,channel_identity_index_json,
                 objective_relationships_json,subjective_relationships_json,
                 subjective_affinity,knowledge_and_experiences_json,long_term_summary,
                 temporary_notes,person_relationships_json,creation_provenance_kind,
                 creation_bootstrap_ref)
             VALUES($1,'person-acceptance-target','2026-W35','[\"acceptance:relationship-target\"]'::jsonb,
                    'formal-run-acceptance','relationship-step',1,1,1000,1000,
                    'PID_ACCEPTANCE_TARGET','{\"real_name\":\"验收目标人物\"}'::jsonb,
                    '{\"qq:acceptance-target\":\"10002\"}'::jsonb,
                    '[]'::jsonb,'[]'::jsonb,0,'[]'::jsonb,
                    '验收目标人物是当前业务修改测试中的已确认联系人。',NULL,
                    '[]'::jsonb,'formal_run',NULL)",
            &[&WORKSPACE_ID],
        )
        .expect("target relationship row");
    inspect
        .execute(
            "INSERT INTO yichen_xingshi.relationship_account_bindings
                (workspace_id,account_key,account_value,record_id,person_id,
                 created_at_unix_ms,updated_at_unix_ms)
             VALUES($1,'qq:acceptance-target','10002','person-acceptance-target',
                    'PID_ACCEPTANCE_TARGET',1000,1000)",
            &[&WORKSPACE_ID],
        )
        .expect("target relationship account binding");

    let mut relationship_request = request(
        "relationship_records",
        "update",
        None,
        Some(1),
        Some(json!({
            "objective_identity_attributes":{"display_name":"验收昵称"},
            "subjective_relationships":["trusted collaborator"],
            "subjective_affinity":120,
            "knowledge_and_experiences":["acceptance memory"],
            "long_term_summary":"known through acceptance",
            "temporary_notes":"follow up",
            "occurred_week":"2026-W35",
            "person_relationships":[{
                "target_person_id":"PID_ACCEPTANCE_TARGET",
                "relation_labels":["trusted peer"],
                "source_refs":["acceptance:relationship-edge"]
            }]
        })),
    );
    relationship_request.person_id = Some("PID_ACCEPTANCE".to_owned());
    let relationship = store
        .mutate_business(
            WORKSPACE_ID,
            "gateway-relationship-update",
            &relationship_request,
        )
        .expect("update subjective relationship fields");
    let relationship_revision = relationship
        .revision
        .expect("relationship modification token");
    assert!(relationship_revision > 1_000_000_000_000);
    let relationship_row = inspect
        .query_one(
            "SELECT permission_group_id,objective_identity_attributes_json,
                    subjective_affinity,subjective_relationships_json
             FROM yichen_xingshi.relationship_records
             WHERE workspace_id=$1 AND record_id='person-acceptance'",
            &[&WORKSPACE_ID],
        )
        .expect("relationship projection");
    assert_eq!(
        relationship_row.get::<_, String>("permission_group_id"),
        STRANGER_GROUP_ID
    );
    assert_eq!(
        relationship_row.get::<_, serde_json::Value>("objective_identity_attributes_json"),
        json!({
            "account_name": "原账户",
            "display_name": "验收昵称",
            "real_name": "验收人物"
        })
    );
    assert_eq!(relationship_row.get::<_, i16>("subjective_affinity"), 120);
    assert_eq!(
        relationship_row.get::<_, serde_json::Value>("subjective_relationships_json"),
        json!(["trusted collaborator"])
    );
    let relationship_edges = inspect
        .query_one(
            "SELECT edge.target_record_id, target.person_id, edge.origin_run_id,
                    edge.origin_step_id, edge.origin_item_index, edge.mutation_id,
                    edge.relation_labels_json, edge.source_refs_json,
                    source.person_relationships_json
             FROM yichen_xingshi.relationship_person_edges edge
             JOIN yichen_xingshi.relationship_records target
               ON target.workspace_id=edge.workspace_id
              AND target.record_id=edge.target_record_id
             JOIN yichen_xingshi.relationship_records source
               ON source.workspace_id=edge.workspace_id
              AND source.record_id=edge.source_record_id
             WHERE edge.workspace_id=$1 AND edge.source_record_id='person-acceptance'",
            &[&WORKSPACE_ID],
        )
        .expect("direct relationship edge projection");
    assert_eq!(
        relationship_edges.get::<_, String>("target_record_id"),
        "person-acceptance-target"
    );
    assert_eq!(
        relationship_edges.get::<_, String>("person_id"),
        "PID_ACCEPTANCE_TARGET"
    );
    assert_eq!(
        relationship_edges.get::<_, Option<String>>("origin_run_id"),
        None
    );
    assert_eq!(
        relationship_edges.get::<_, Option<String>>("origin_step_id"),
        None
    );
    assert_eq!(
        relationship_edges.get::<_, Option<i32>>("origin_item_index"),
        None
    );
    assert_eq!(
        relationship_edges.get::<_, Option<String>>("mutation_id"),
        Some("gateway-relationship-update".to_owned())
    );
    assert_eq!(
        relationship_edges.get::<_, serde_json::Value>("relation_labels_json"),
        json!(["trusted peer"])
    );
    assert_eq!(
        relationship_edges.get::<_, serde_json::Value>("source_refs_json"),
        json!(["acceptance:relationship-edge"])
    );
    assert_eq!(
        relationship_edges.get::<_, serde_json::Value>("person_relationships_json"),
        json!([{
            "target_person_id":"PID_ACCEPTANCE_TARGET",
            "relation_labels":["trusted peer"],
            "source_refs":["acceptance:relationship-edge"]
        }])
    );
    let relationship_discovery = store
        .query_business(&RuntimeBusinessQueryRequest {
            workspace_id: WORKSPACE_ID.to_owned(),
            dataset: "relationship_records".to_owned(),
            query_text: Some("验收".to_owned()),
            organization_id: None,
            activity_scope: None,
            limit: 8,
            offset: 0,
            max_output_bytes: 8_192,
        })
        .expect("compact relationship discovery query");
    let discovery = relationship_discovery["records"]
        .as_array()
        .expect("relationship discovery records")
        .iter()
        .find(|record| record["record_id"] == json!("person-acceptance"))
        .expect("updated relationship in discovery results");
    assert_eq!(discovery["outgoing_person_relationship_count"], json!(1));
    assert_eq!(
        discovery["person_relationships_projection_current"],
        json!(true)
    );
    assert!(
        discovery.get("person_relationships").is_none(),
        "the discovery index must not expand the full directed-edge payload"
    );
    let relationship_detail = store
        .get_business_chunk(&RuntimeBusinessGetRequest {
            workspace_id: WORKSPACE_ID.to_owned(),
            dataset: "relationship_records".to_owned(),
            record_id: "person-acceptance".to_owned(),
            revision: relationship_revision,
            byte_offset: 0,
            max_output_bytes: 32_768,
        })
        .expect("relationship detail read");
    let relationship_detail: serde_json::Value = serde_json::from_str(
        relationship_detail["chunk_text"]
            .as_str()
            .expect("full relationship detail chunk"),
    )
    .expect("relationship detail json");
    assert_eq!(
        relationship_detail["person_relationships_projection_current"],
        json!(true)
    );
    assert_eq!(
        relationship_detail["relationship_graph"]["beichen_edge"]["target_node"],
        json!("beichen_core")
    );
    assert_eq!(
        relationship_detail["relationship_graph"]["person_edges"][0]["target_person_id"],
        json!("PID_ACCEPTANCE_TARGET")
    );
    relationship_no_effect_acceptance(
        &store, &mut inspect, &relationship_request, relationship_revision,
    );
    inspect
        .execute(
            "DELETE FROM yichen_xingshi.relationship_person_edges
             WHERE workspace_id=$1 AND source_record_id='person-acceptance'",
            &[&WORKSPACE_ID],
        )
        .expect("remove only the rebuildable projection");
    let stale_discovery = store
        .query_business(&RuntimeBusinessQueryRequest {
            workspace_id: WORKSPACE_ID.to_owned(),
            dataset: "relationship_records".to_owned(),
            query_text: Some("验收".to_owned()),
            organization_id: None,
            activity_scope: None,
            limit: 8,
            offset: 0,
            max_output_bytes: 8_192,
        })
        .expect("stale relationship discovery query");
    let stale_discovery = stale_discovery["records"]
        .as_array()
        .expect("stale relationship discovery records")
        .iter()
        .find(|record| record["record_id"] == json!("person-acceptance"))
        .expect("relationship remains visible after its derived edge is missing");
    assert_eq!(
        stale_discovery["person_relationships_projection_current"],
        json!(false),
        "a missing projection must not look like an authoritative empty graph"
    );
    let stale_detail = store
        .get_business_chunk(&RuntimeBusinessGetRequest {
            workspace_id: WORKSPACE_ID.to_owned(),
            dataset: "relationship_records".to_owned(),
            record_id: "person-acceptance".to_owned(),
            revision: relationship_revision,
            byte_offset: 0,
            max_output_bytes: 32_768,
        })
        .expect("stale relationship detail read");
    let stale_detail: serde_json::Value = serde_json::from_str(
        stale_detail["chunk_text"]
            .as_str()
            .expect("full stale relationship detail chunk"),
    )
    .expect("stale relationship detail json");
    assert_eq!(
        stale_detail["person_relationships_projection_current"],
        json!(false)
    );
    assert_eq!(
        stale_detail["person_relationships"][0]["target_person_id"],
        json!("PID_ACCEPTANCE_TARGET"),
        "the exact reader retains the authoritative graph rather than silently replacing it"
    );
    let mut repair = relationship_request.clone();
    repair.expected_revision = None;
    repair.expected_modified_at_unix_ms = Some(relationship_revision);
    let repaired = store
        .mutate_business(WORKSPACE_ID, "gateway-relationship-rebuild-edge", &repair)
        .expect("same authoritative content but a real edge projection repair");
    assert_eq!(repaired.disposition, "updated");
    assert!(repaired.revision > Some(relationship_revision));
    let projected_edges: i64 = inspect.query_one(
        "SELECT count(*) FROM yichen_xingshi.relationship_person_edges
         WHERE workspace_id=$1 AND source_record_id='person-acceptance'",
        &[&WORKSPACE_ID],
    ).unwrap().get(0);
    assert_eq!(projected_edges, 1);

    let mut remove = repair;
    remove.expected_modified_at_unix_ms = repaired.revision;
    remove.payload = Some(json!({
        "remove_objective_identity_attribute_keys": ["account_name", "already-absent"],
    }));
    let removed = store
        .mutate_business(WORKSPACE_ID, "gateway-relationship-remove-attribute", &remove)
        .expect("remove one exact objective identity key");
    assert_eq!(removed.disposition, "updated");
    assert!(removed.revision > repaired.revision);
    let attributes: serde_json::Value = inspect.query_one(
        "SELECT objective_identity_attributes_json FROM yichen_xingshi.relationship_records
         WHERE workspace_id=$1 AND record_id='person-acceptance'", &[&WORKSPACE_ID],
    ).unwrap().get(0);
    assert_eq!(attributes, json!({"real_name":"验收人物","display_name":"验收昵称"}));
    let stale_remove = store
        .mutate_business(WORKSPACE_ID, "gateway-relationship-stale-removal", &remove)
        .expect_err("stale CAS is not a no-op even when the key is absent");
    assert_eq!(stale_remove.kind(), XingshiFormalErrorKind::Conflict);
    remove.expected_modified_at_unix_ms = removed.revision;
    let absent = store
        .mutate_business(WORKSPACE_ID, "gateway-relationship-already-absent", &remove)
        .expect("deleting an absent key at the current CAS is a no-op");
    assert_eq!(absent.disposition, "unchanged");
    assert_eq!(absent.revision, removed.revision);

    let cognition = store
        .mutate_business(
            WORKSPACE_ID,
            "gateway-cognition-create",
            &request(
                "cognition_records",
                "create",
                None,
                None,
                Some(json!({
                    "content":"acceptance cognition","score":70,
                    "tags":["acceptance"],"short_summary":"acceptance cognition",
                    "domain":"testing","action_hint":"retain"
                })),
            ),
        )
        .expect("create cognition");
    let cognition_revision = cognition.revision.expect("cognition modification token");
    let cognition_updated = store
        .mutate_business(
            WORKSPACE_ID,
            "gateway-cognition-update",
            &request(
                "cognition_records",
                "update",
                Some(&cognition.record_id),
                Some(cognition_revision),
                Some(json!({
                    "content":"updated cognition","score":75,
                    "tags":["acceptance","updated"],"short_summary":"updated cognition",
                    "domain":"testing","action_hint":"retain carefully"
                })),
            ),
        )
        .expect("update cognition");
    let cognition_updated_revision = cognition_updated
        .revision
        .expect("updated cognition modification token");
    assert!(cognition_updated_revision > cognition_revision);
    let epoch: i64 = inspect
        .query_one(
            "SELECT current_set_epoch FROM yichen_xingshi.cognition_workspace_epochs
             WHERE workspace_id=$1",
            &[&WORKSPACE_ID],
        )
        .expect("cognition epoch")
        .get(0);
    assert_eq!(epoch, 2);

    let knowledge = store
        .mutate_business(
            WORKSPACE_ID,
            "gateway-knowledge-create",
            &request(
                "temporary_knowledge",
                "create",
                None,
                None,
                Some(json!({
                    "content":"temporary acceptance fact",
                    "classification_basis":"knowledge-like test input",
                    "notes":"retain this optional note",
                    "tags":["acceptance","temporary"]
                })),
            ),
        )
        .expect("create temporary knowledge");
    let knowledge_revision = knowledge.revision.expect("knowledge modification token");
    let knowledge_updated = store
        .mutate_business(
            WORKSPACE_ID,
            "gateway-knowledge-update",
            &request(
                "temporary_knowledge",
                "update",
                Some(&knowledge.record_id),
                Some(knowledge_revision),
                Some(json!({
                    "content":"updated temporary acceptance fact",
                    "classification_basis":"rechecked knowledge-like input"
                })),
            ),
        )
        .expect("update temporary knowledge");
    let knowledge_updated_revision = knowledge_updated
        .revision
        .expect("updated knowledge modification token");
    assert!(knowledge_updated_revision > knowledge_revision);
    let knowledge_optional = inspect
        .query_one(
            "SELECT notes,tags_json FROM yichen_xingshi.temporary_knowledge_records
             WHERE workspace_id=$1 AND knowledge_id=$2",
            &[&WORKSPACE_ID, &knowledge.record_id],
        )
        .expect("updated temporary knowledge optional fields");
    assert_eq!(
        knowledge_optional
            .get::<_, Option<String>>("notes")
            .as_deref(),
        Some("retain this optional note")
    );
    assert_eq!(
        knowledge_optional.get::<_, Option<serde_json::Value>>("tags_json"),
        Some(json!(["acceptance", "temporary"]))
    );
    let deleted_knowledge = store
        .mutate_business(
            WORKSPACE_ID,
            "gateway-knowledge-delete",
            &request(
                "temporary_knowledge",
                "delete",
                Some(&knowledge.record_id),
                Some(knowledge_updated_revision),
                None,
            ),
        )
        .expect("delete direct temporary knowledge");
    assert_eq!(deleted_knowledge.revision, None);

    let organization = store
        .mutate_business(
            WORKSPACE_ID,
            "gateway-org-create",
            &request(
                "social_organizations",
                "create",
                None,
                None,
                Some(json!({
                    "organization_kind":"group","title":"Acceptance group"
                })),
            ),
        )
        .expect("create organization");
    let organization_revision = organization
        .revision
        .expect("organization modification token");
    let attached = store
        .mutate_business(
            WORKSPACE_ID,
            "gateway-membership-attach",
            &request(
                "social_organizations",
                "membership_attach",
                Some(&organization.record_id),
                Some(organization_revision),
                Some(json!({
                    "person_record_id":"person-acceptance","relation_label":"member"
                })),
            ),
        )
        .expect("attach membership");
    let attached_revision = attached.revision.expect("attached modification token");
    assert!(attached_revision > organization_revision);
    let blocked = store.mutate_business(WORKSPACE_ID, "gateway-org-delete-with-member",
        &request("social_organizations", "delete", Some(&organization.record_id), Some(attached_revision), None))
        .expect_err("organization delete must not cascade away a member without its own audit");
    assert_eq!(blocked.diagnostic_code(), "xingshi.business.organization_has_members");
    let detached = store
        .mutate_business(
            WORKSPACE_ID,
            "gateway-membership-detach",
            &request(
                "social_organizations",
                "membership_detach",
                Some(&organization.record_id),
                Some(attached_revision),
                Some(json!({"person_record_id":"person-acceptance"})),
            ),
        )
        .expect("detach membership");
    let detached_revision = detached.revision.expect("detached modification token");
    assert!(detached_revision > attached_revision);
    let detached_rows: i64 = inspect
        .query_one(
            "SELECT count(*) FROM yichen_xingshi.social_organization_memberships
             WHERE workspace_id=$1 AND organization_id=$2 AND person_record_id='person-acceptance'",
            &[&WORKSPACE_ID, &organization.record_id],
        )
        .expect("detached membership absence")
        .get(0);
    assert_eq!(detached_rows, 0);
    let detached_before: serde_json::Value = inspect.query_one(
        "SELECT before_row_json FROM yichen_xingshi.business_mutation_receipts
         WHERE workspace_id=$1 AND mutation_id='gateway-membership-detach'", &[&WORKSPACE_ID],
    ).unwrap().get(0);
    assert_eq!(detached_before["membership_before"]["person_record_id"], "person-acceptance");
    assert_eq!(detached_before["membership_before"]["relation_label"], "member");

    let reattached = store
        .mutate_business(
            WORKSPACE_ID,
            "gateway-membership-reattach",
            &request(
                "social_organizations",
                "membership_attach",
                Some(&organization.record_id),
                Some(detached_revision),
                Some(json!({
                    "person_record_id":"person-acceptance","relation_label":"member-again",
                    "notes":"reattached after an explicit removal"
                })),
            ),
        )
        .expect("reattach detached membership");
    let reattached_revision = reattached.revision.expect("reattached modification token");
    assert!(reattached_revision > detached_revision);
    let membership = inspect
        .query_one(
            "SELECT relation_label,notes,source_refs_json,
                    created_at_unix_ms,updated_at_unix_ms
             FROM yichen_xingshi.social_organization_memberships
             WHERE workspace_id=$1 AND organization_id=$2 AND person_record_id='person-acceptance'",
            &[&WORKSPACE_ID, &organization.record_id],
        )
        .expect("reattached membership row");
    assert_eq!(
        membership.get::<_, String>("relation_label"),
        "member-again"
    );
    assert_eq!(
        membership.get::<_, String>("notes"),
        "reattached after an explicit removal"
    );
    assert_eq!(
        membership.get::<_, serde_json::Value>("source_refs_json"),
        json!(["acceptance:source-a", "acceptance:source-b"])
    );
    assert!(
        membership.get::<_, i64>("updated_at_unix_ms")
            >= membership.get::<_, i64>("created_at_unix_ms")
    );

    let duplicate_active_attach = store
        .mutate_business(
            WORKSPACE_ID,
            "gateway-membership-duplicate-active-attach",
            &request(
                "social_organizations",
                "membership_attach",
                Some(&organization.record_id),
                Some(reattached_revision),
                Some(json!({
                    "person_record_id":"person-acceptance","relation_label":"member",
                    "notes":"must not overwrite an existing membership"
                })),
            ),
        )
        .expect_err("active membership cannot be attached twice");
    assert_eq!(
        duplicate_active_attach.kind(),
        XingshiFormalErrorKind::Conflict
    );
    let organization_revision: i64 = inspect
        .query_one(
            "SELECT revision FROM yichen_xingshi.social_organizations
             WHERE workspace_id=$1 AND organization_id=$2",
            &[&WORKSPACE_ID, &organization.record_id],
        )
        .expect("organization revision after rejected duplicate attach")
        .get(0);
    assert_eq!(
        organization_revision,
        i64::try_from(reattached_revision).expect("business_mutation_acceptance::business_mutation_acceptance_proves_idempotency_cas_formal_isolation_and_backup_receipts: expected the operation to succeed")
    );

    let receipt_changes: i64 = inspect
        .query_one(
            "SELECT count(*) FROM yichen_xingshi.backup_change_ledger
             WHERE workspace_id=$1 AND table_name='business_mutation_receipts'
               AND row_key IN ('gateway-event-create','gateway-membership-detach')",
            &[&WORKSPACE_ID],
        )
        .expect("receipt backup changes")
        .get(0);
    assert_eq!(receipt_changes, 2);

    direct_person_creation_acceptance(&store, &mut inspect);
    journal_delete_source_evidence_acceptance(&store, &mut inspect, catalog.connect(&target).unwrap());
    business_update_effects_acceptance(&store, &mut inspect);
    self_identity_acceptance::assert_self_identity(&store, &mut inspect);
    catalog.apply_migrations(
        &target,
        &yichen_xingshi_runtime::beichen_governance_migration_set().expect("governance migrations"),
    ).expect("apply governance schema for protected relationship deletion");
    relationship_delete_acceptance::assert_relationship_delete(&store, &mut inspect);

    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("stop isolated cluster");
    fs::remove_dir_all(root).expect("remove isolated cluster");
}

fn relationship_no_effect_acceptance(
    store: &PostgresXingshiFormalStore,
    inspect: &mut postgres::Client,
    original: &BusinessMutationRequest,
    revision: u64,
) {
    let read_projection = |inspect: &mut postgres::Client| -> serde_json::Value {
        inspect.query_one(
            "SELECT jsonb_build_object(
                'row', to_jsonb(r), 'row_xmin', r.xmin::text,
                'bindings', (SELECT jsonb_agg(jsonb_build_array(to_jsonb(b), b.xmin::text))
                             FROM yichen_xingshi.relationship_account_bindings b
                             WHERE b.workspace_id=r.workspace_id AND b.record_id=r.record_id),
                'edges', (SELECT jsonb_agg(jsonb_build_array(to_jsonb(e), e.xmin::text))
                          FROM yichen_xingshi.relationship_person_edges e
                          WHERE e.workspace_id=r.workspace_id AND e.source_record_id=r.record_id))
             FROM yichen_xingshi.relationship_records r
             WHERE r.workspace_id=$1 AND r.record_id='person-acceptance'",
            &[&WORKSPACE_ID],
        ).expect("read business and projection identity").get(0)
    };
    let before = read_projection(inspect);
    let mut same = original.clone();
    same.expected_revision = None;
    same.expected_modified_at_unix_ms = Some(revision);
    let mut affinity_only = same.clone();
    affinity_only.payload = Some(json!({"subjective_affinity": 120}));
    for (id, request) in [
        ("gateway-relationship-noop-affinity", affinity_only),
        ("gateway-relationship-noop-complete", same),
    ] {
        let receipt = store.mutate_business(WORKSPACE_ID, id, &request).expect("same value");
        assert_eq!(receipt.disposition, "unchanged");
        assert_eq!(receipt.revision, Some(revision));
        assert_eq!(receipt.mutation_id, id);
        assert_eq!(
            store.mutate_business(WORKSPACE_ID, id, &request).expect("same-ID replay"),
            receipt,
        );
        assert_eq!(
            store.get_business_mutation_receipt(WORKSPACE_ID, id).expect("audit readback"),
            Some(receipt),
        );
    }
    assert_eq!(read_projection(inspect), before, "not even a physical row/edge/binding rewrite");
    let receipts = inspect.query(
        "SELECT mutation_id, request_sha256, disposition, before_revision, result_revision,
                before_row_json IS NULL, result_json ->> 'disposition'
         FROM yichen_xingshi.business_mutation_receipts
         WHERE workspace_id=$1 AND mutation_id LIKE 'gateway-relationship-noop-%'
         ORDER BY mutation_id",
        &[&WORKSPACE_ID],
    ).unwrap();
    assert_eq!(receipts.len(), 2);
    assert_ne!(receipts[0].get::<_, String>(0), receipts[1].get::<_, String>(0));
    assert_ne!(receipts[0].get::<_, String>(1), receipts[1].get::<_, String>(1));
    for row in receipts {
        assert_eq!(row.get::<_, String>(2), "updated");
        assert_eq!(row.get::<_, i64>(3), revision as i64);
        assert_eq!(row.get::<_, i64>(4), revision as i64);
        assert!(row.get::<_, bool>(5), "no before-image needed for a no-op");
        assert_eq!(row.get::<_, String>(6), "updated", "persisted receipt remains readable");
    }
}

fn business_update_effects_acceptance(
    store: &PostgresXingshiFormalStore,
    inspect: &mut postgres::Client,
) {
    let cases = [
        ("event_records", "event_records", "record_id",
            json!({"summary":"effect fixture","occurred_week":"2026-W35"}),
            json!({"notes":"event notes","score":80})),
        ("cognition_records", "cognition_records", "cognition_id",
            json!({"content":"cognition fixture"}),
            json!({"notes":"cognition notes","score":70,"tags":["fixture"],
                   "classification_basis":"basis","short_summary":"summary",
                   "domain":"fixture","action_hint":"hint"})),
        ("temporary_knowledge", "temporary_knowledge_records", "knowledge_id",
            json!({"content":"knowledge fixture"}),
            json!({"notes":"knowledge notes","tags":["fixture"],"classification_basis":"basis"})),
        ("social_organizations", "social_organizations", "organization_id",
            json!({"organization_kind":"group","title":"organization fixture"}),
            json!({"perception":"perception","member_notes":"member notes",
                   "acquaintance_notes":"acquaintance notes","memo":"memo","tags":["fixture"]})),
        ("weekly_journals", "weekly_journals", "journal_id",
            json!({"title":"fixture","content":"weekly","period_start":"2026-08-24","period_end":"2026-08-30"}), json!({})),
        ("monthly_journals", "monthly_journals", "journal_id",
            json!({"title":"fixture","content":"monthly","period_start":"2026-08-01","period_end":"2026-08-31"}),
            json!({"last_month_plan_review":"review","new_month_plan":"plan"})),
        ("yearly_journals", "yearly_journals", "journal_id",
            json!({"title":"fixture","content":"yearly","period_start":"2026-01-01","period_end":"2026-12-31"}), json!({})),
    ];
    for (dataset, table, key, required, optional) in cases {
        let id = |suffix: &str| format!("effects-{dataset}-{suffix}");
        let column = |field: &str| if field == "tags" { "tags_json".to_owned() } else { field.to_owned() };
        let optional = optional.as_object().unwrap();
        let mut full = required.clone();
        full.as_object_mut().unwrap().extend(optional.clone());
        let create = request(dataset, "create", None, None, Some(full));
        let created = store.mutate_business(WORKSPACE_ID, &id("create"), &create)
            .unwrap_or_else(|error| panic!("create {dataset}: {error:?}"));
        let read = |inspect: &mut postgres::Client| -> serde_json::Value {
            inspect.query_one(
                &format!("SELECT jsonb_build_array(to_jsonb(t), t.xmin::text)
                          FROM yichen_xingshi.{table} t WHERE workspace_id=$1 AND {key}=$2"),
                &[&WORKSPACE_ID, &created.record_id],
            ).unwrap().get(0)
        };
        let cognition_index = |inspect: &mut postgres::Client| -> serde_json::Value {
            inspect.query_one(
                "SELECT jsonb_build_array(to_jsonb(f), f.xmin::text, to_jsonb(e), e.xmin::text)
                 FROM yichen_xingshi.cognition_fast_map f
                 JOIN yichen_xingshi.cognition_workspace_epochs e USING (workspace_id)
                 WHERE f.workspace_id=$1 AND f.cognition_id=$2",
                &[&WORKSPACE_ID, &created.record_id],
            ).unwrap().get(0)
        };
        let before = read(inspect);
        let index_before = (dataset == "cognition_records").then(|| cognition_index(inspect));
        let mut update = request(dataset, "update", Some(&created.record_id), None, Some(required));
        update.expected_modified_at_unix_ms = created.revision;
        update.source_refs.reverse();
        let unchanged = store.mutate_business(WORKSPACE_ID, &id("same"), &update)
            .unwrap_or_else(|error| panic!("same {dataset}: {error:?}"));
        assert_eq!(unchanged.disposition, "unchanged", "{dataset}");
        assert_eq!(unchanged.revision, created.revision);
        assert_eq!(read(inspect), before, "{dataset} must not be physically rewritten");
        if let Some(index_before) = index_before {
            assert_eq!(cognition_index(inspect), index_before, "no fast-map or epoch rewrite");
        }
        update.source_refs = vec!["acceptance:new-source".to_owned()];
        let new_source = store.mutate_business(WORKSPACE_ID, &id("source"), &update)
            .unwrap_or_else(|error| panic!("source-only edit {dataset}: {error:?}"));
        assert_eq!(new_source.disposition, "updated");
        assert!(new_source.revision > created.revision);
        let with_source = read(inspect);
        assert_eq!(with_source[0]["source_refs_json"], json!(["acceptance:new-source"]));
        for (field, value) in optional {
            assert_eq!(&with_source[0][column(field)], value, "omission must not clear {dataset}.{field}");
        }
        if optional.is_empty() {
            continue;
        }
        update.expected_modified_at_unix_ms = new_source.revision;
        update.payload.as_mut().unwrap()["clear_fields"] = json!(optional.keys().collect::<Vec<_>>());
        let cleared = store.mutate_business(WORKSPACE_ID, &id("clear"), &update)
            .unwrap_or_else(|error| panic!("clear {dataset}: {error:?}"));
        assert_eq!(cleared.disposition, "updated");
        assert!(cleared.revision > new_source.revision);
        let after = read(inspect);
        for field in optional.keys() {
            assert!(after[0].get(column(field)).unwrap().is_null(), "clear {dataset}.{field}");
        }
        update.expected_modified_at_unix_ms = cleared.revision;
        let repeated_clear = store.mutate_business(WORKSPACE_ID, &id("clear-again"), &update)
            .unwrap_or_else(|error| panic!("repeat clear {dataset}: {error:?}"));
        assert_eq!(repeated_clear.disposition, "unchanged");
        assert_eq!(repeated_clear.revision, cleared.revision);
        assert_eq!(read(inspect), after);
        if dataset == "cognition_records" {
            inspect.execute(
                "DELETE FROM yichen_xingshi.cognition_fast_map WHERE workspace_id=$1 AND cognition_id=$2",
                &[&WORKSPACE_ID, &created.record_id],
            ).unwrap();
            let repaired = store.mutate_business(WORKSPACE_ID, &id("repair-projection"), &update)
                .expect("missing fast-map requires a real repair");
            assert_eq!(repaired.disposition, "updated");
            assert!(repaired.revision > cleared.revision);
            assert_eq!(cognition_index(inspect)[0]["cognition_revision"], json!(repaired.revision));
        }
        if dataset == "social_organizations" {
            membership_update_effects_acceptance(
                store, inspect, &created.record_id, cleared.revision.unwrap(),
            );
        }
    }
}

fn membership_update_effects_acceptance(
    store: &PostgresXingshiFormalStore,
    inspect: &mut postgres::Client,
    organization_id: &str,
    revision: u64,
) {
    let mut update = request(
        "social_organizations", "membership_attach", Some(organization_id), None,
        Some(json!({"person_record_id":"person-acceptance-target","relation_label":"member","notes":"note"})),
    );
    update.expected_modified_at_unix_ms = Some(revision);
    let attached = store.mutate_business(WORKSPACE_ID, "effects-member-attach", &update).unwrap();
    let read = |inspect: &mut postgres::Client| -> serde_json::Value {
        inspect.query_one(
            "SELECT jsonb_build_array(to_jsonb(m), m.xmin::text, to_jsonb(o), o.xmin::text)
             FROM yichen_xingshi.social_organization_memberships m
             JOIN yichen_xingshi.social_organizations o USING (workspace_id, organization_id)
             WHERE m.workspace_id=$1 AND m.organization_id=$2
               AND m.person_record_id='person-acceptance-target'",
            &[&WORKSPACE_ID, &organization_id],
        ).unwrap().get(0)
    };
    let before = read(inspect);
    update.action = "membership_update".to_owned();
    update.expected_modified_at_unix_ms = attached.revision;
    let same = store.mutate_business(WORKSPACE_ID, "effects-member-same", &update).unwrap();
    assert_eq!(same.disposition, "unchanged");
    assert_eq!(same.revision, attached.revision);
    assert_eq!(read(inspect), before);
    update.source_refs = vec!["acceptance:new-member-source".to_owned()];
    let new_source = store.mutate_business(WORKSPACE_ID, "effects-member-source", &update).unwrap();
    assert_eq!(new_source.disposition, "membership_updated");
    assert!(new_source.revision > attached.revision);
    update.expected_modified_at_unix_ms = new_source.revision;
    update.payload = Some(json!({"person_record_id":"person-acceptance-target","clear_fields":["notes"]}));
    let clear = store.mutate_business(WORKSPACE_ID, "effects-member-clear", &update).unwrap();
    assert_eq!(clear.disposition, "membership_updated");
    let after = read(inspect);
    assert_eq!(after[0]["relation_label"], json!("member"));
    assert!(after[0]["notes"].is_null());
    assert_eq!(after[0]["source_refs_json"], json!(["acceptance:new-member-source"]));
    update.expected_modified_at_unix_ms = clear.revision;
    let no_change = store.mutate_business(WORKSPACE_ID, "effects-member-clear-again", &update).unwrap();
    assert_eq!(no_change.disposition, "unchanged");
    assert_eq!(no_change.revision, clear.revision);
    assert_eq!(read(inspect), after);
}

fn direct_person_creation_acceptance(store: &PostgresXingshiFormalStore, inspect: &mut postgres::Client) {
    let mut create = request("relationship_records", "create", None, None, Some(json!({
        "objective_identity_attributes": {}, "channel_identities": [],
        "objective_relationships": [], "subjective_relationships": [], "subjective_affinity": 0,
        "knowledge_and_experiences": ["source-backed synthetic contact"],
        "long_term_summary": "Synthetic person whose online account is not yet known.", "occurred_week": "2026-W40"
    })));
    let created = store.mutate_business(WORKSPACE_ID, "synthetic-direct-person-create", &create).expect("direct person create");
    let person_id = created.person_id.as_deref().expect("domain-issued person id");
    assert!(person_id.starts_with("PID_"));
    assert_eq!(person_id.len(), 30);
    assert_eq!(created.record_id, person_id);
    assert_eq!(store.mutate_business(WORKSPACE_ID, "synthetic-direct-person-create", &create).unwrap(), created);
    let row = inspect.query_one("SELECT permission_group_id,creation_provenance_kind,origin_run_id,channel_identity_index_json FROM yichen_xingshi.relationship_records WHERE workspace_id=$1 AND person_id=$2", &[&WORKSPACE_ID,&person_id]).unwrap();
    assert_eq!(row.get::<_,String>(0), STRANGER_GROUP_ID);
    assert_eq!(row.get::<_,String>(1), "direct_business");
    assert!(row.get::<_,Option<String>>(2).is_none());
    assert_eq!(row.get::<_,serde_json::Value>(3), json!({}));
    let mut update = request("relationship_records", "update", None, created.revision, Some(json!({"temporary_notes":"direct source-backed revision"})));
    update.person_id = Some(person_id.to_owned());
    let changed = store.mutate_business(WORKSPACE_ID,"synthetic-direct-person-update",&update).unwrap();
    assert_eq!(changed.disposition,"updated");
    assert_eq!(store.mutate_business(WORKSPACE_ID,"synthetic-direct-person-stale",&update).unwrap_err().kind(),XingshiFormalErrorKind::Conflict);
    let unchanged = inspect.query_one("SELECT long_term_summary,temporary_notes FROM yichen_xingshi.relationship_records WHERE workspace_id=$1 AND person_id=$2", &[&WORKSPACE_ID,&person_id]).unwrap();
    assert_eq!(unchanged.get::<_,String>(0),"Synthetic person whose online account is not yet known.");
    assert_eq!(unchanged.get::<_,String>(1),"direct source-backed revision");
    create.payload.as_mut().unwrap()["permission_group_id"] = json!("core_admin");
    assert_eq!(store.mutate_business(WORKSPACE_ID,"synthetic-direct-person-governance-bypass",&create).unwrap_err().kind(),XingshiFormalErrorKind::InvalidRequest);
    create.payload.as_mut().unwrap().as_object_mut().unwrap().remove("permission_group_id");
    create.person_id=Some("PID_MODEL_CHOSEN".to_owned());
    assert_eq!(store.mutate_business(WORKSPACE_ID,"synthetic-direct-person-self-id",&create).unwrap_err().kind(),XingshiFormalErrorKind::InvalidRequest);
    create.person_id=None;
    create.payload.as_mut().unwrap()["channel_identities"]=json!([{"action":"upsert","ingress_domain":"yichen_native","stable_endpoint":"beichen-global","channel_account_id":"a".repeat(64)}]);
    assert_eq!(store.mutate_business(WORKSPACE_ID,"synthetic-direct-person-native-bypass",&create).unwrap_err().kind(),XingshiFormalErrorKind::InvalidRequest);
    create.dataset="formal_memory".to_owned();
    assert_eq!(store.mutate_business(WORKSPACE_ID,"synthetic-direct-formal-memory-bypass",&create).unwrap_err().kind(),XingshiFormalErrorKind::InvalidRequest);
    for (dataset,payload) in [("cognition_records",json!({"content":"synthetic cognition","tags":["synthetic"]})),("temporary_knowledge",json!({"content":"synthetic knowledge"}))] {
        let created=store.mutate_business(WORKSPACE_ID,&format!("synthetic-{dataset}-create"),&request(dataset,"create",None,None,Some(payload.clone()))).unwrap();
        let mut payload=payload;
        payload["content"]=json!("revised synthetic content");
        let updated=store.mutate_business(WORKSPACE_ID,&format!("synthetic-{dataset}-update"),&request(dataset,"update",Some(&created.record_id),created.revision,Some(payload))).unwrap();
        assert_eq!(updated.disposition,"updated");
    }
    let receipt_count:i64=inspect.query_one("SELECT count(*) FROM yichen_xingshi.business_mutation_receipts WHERE workspace_id=$1 AND mutation_id LIKE 'synthetic-direct-person-%'", &[&WORKSPACE_ID]).unwrap().get(0);
    assert_eq!(receipt_count,2);
}

fn journal_delete_source_evidence_acceptance(
    store: &PostgresXingshiFormalStore,
    inspect: &mut postgres::Client,
    source_client: postgres::Client,
) {
    use yichen_xingshi_runtime::{FormalTaskKind, HostBusinessBundleFreezeRequest,
        PostgresHostBusinessBundleService, FORMAL_JOURNAL_SOURCE_DELETED_SQL,
        XINGSHI_HISTORY_RETENTION_MS, host_business_source_coverage_sha256,
        validate_current_journal_source, validate_host_business_bundle};
    let source_run = "formal-deletable-source";
    let month_run = "formal-deletion-consumer";
    let weekly_period = "2026-W33";
    for (run, kind, period, status, start, end) in [
        (source_run, "weekly_journal", weekly_period, "completed", 1_786_320_000_000_i64, 1_786_924_800_000_i64),
        (month_run, "monthly_journal", "2026-08", "pending", 1_785_542_400_000_i64, 1_788_220_800_000_i64),
    ] {
        inspect.execute(
            "INSERT INTO yichen_xingshi.formal_runs
             (run_id,job_id,workspace_id,task_kind,period_key,generation,trigger_kind,status,timezone_name,
              window_start_unix_ms,window_end_exclusive_unix_ms,graph_id,graph_hash,binding_version,
              prompt_bundle_hash,output_contract_version,route_json,revision,created_at_unix_ms,updated_at_unix_ms)
             VALUES($1,$1 || '-job',$2,$3,$4,1,'manual',$5,'UTC',$6,$7,'graph',repeat('a',64),1,
                    repeat('b',64),1,'{}',1,1000,2000)",
            &[&run, &WORKSPACE_ID, &kind, &period, &status, &start, &end],
        ).unwrap();
        inspect.execute(
            "INSERT INTO yichen_xingshi.formal_period_heads
             (workspace_id,task_kind,period_key,head_run_id,head_generation,revision,updated_at_unix_ms)
             VALUES($1,$2,$3,$4,1,1,2000)", &[&WORKSPACE_ID, &kind, &period, &run],
        ).unwrap();
    }
    inspect.execute(
        "INSERT INTO yichen_xingshi.weekly_journals
         (workspace_id,journal_id,title,content,week_start,week_end,source_refs_json,origin_run_id,
          origin_step_id,revision,created_at_unix_ms,updated_at_unix_ms)
         VALUES($1,$2,'source title','source body preserved in the frozen bundle','2026-08-10','2026-08-16',
                '[]',$3,'journal-step',1,1000,2000)", &[&WORKSPACE_ID, &weekly_period, &source_run],
    ).unwrap();
    inspect.execute(
        "INSERT INTO yichen_xingshi.formal_steps
         (run_id,step_id,step_kind,status,attempt,input_sha256,output_sha256,input_artifact_refs_json,
          started_at_unix_ms,finished_at_unix_ms)
         VALUES($1,'journal-step','contribution_commit','completed',1,repeat('a',64),repeat('b',64),'[]',1000,2000)",
        &[&source_run],
    ).unwrap();
    inspect.execute(
        "INSERT INTO yichen_xingshi.commit_receipts
         (commit_id,run_id,step_id,output_sha256,row_counts_json,commit_sha256,committed_at_unix_ms)
         VALUES('deletable-source-commit',$1,'journal-step',repeat('b',64),'{\"weekly_journals\":1}',repeat('c',64),2000)",
        &[&source_run],
    ).unwrap();
    inspect.execute(
        "INSERT INTO yichen_xingshi.run_receipts
         (receipt_id,run_id,status,barrier_summary_json,commit_ids_json,result_json,result_sha256,completed_at_unix_ms)
         VALUES('deletable-source-completion',$1,'completed','{}','[\"deletable-source-commit\"]','{}',repeat('d',64),2000)",
        &[&source_run],
    ).unwrap();
    inspect.execute("INSERT INTO yichen_xingshi.formal_memory_m01_watermarks
        VALUES($1,421,2000)", &[&WORKSPACE_ID]).unwrap();
    let history = |inspect: &mut postgres::Client| -> serde_json::Value {
        inspect.query_one(
            "SELECT jsonb_build_object(
             'run',(SELECT to_jsonb(r) FROM yichen_xingshi.formal_runs r WHERE run_id=$2),
             'head',(SELECT to_jsonb(h) FROM yichen_xingshi.formal_period_heads h WHERE head_run_id=$2),
             'completion',(SELECT to_jsonb(c) FROM yichen_xingshi.run_receipts c WHERE run_id=$2),
             'commit',(SELECT to_jsonb(c) FROM yichen_xingshi.commit_receipts c WHERE run_id=$2),
             'watermark',(SELECT to_jsonb(w) FROM yichen_xingshi.formal_memory_m01_watermarks w WHERE workspace_id=$1))",
            &[&WORKSPACE_ID, &source_run],
        ).unwrap().get(0)
    };
    let before_history = history(inspect);
    let business = PostgresHostBusinessBundleService::new(source_client);
    let freeze_request = |keys: Vec<String>| HostBusinessBundleFreezeRequest {
        run_id: month_run.into(),
        coverage_sha256: host_business_source_coverage_sha256(FormalTaskKind::MonthlyJournal,
            "2026-08", &keys, &[], &[]).unwrap(),
        source_period_keys: keys, source_weekly_period_keys: vec![], source_monthly_period_keys: vec![],
        trigger_run_id: None, prior_month_period_key: None, formal_memory_source_bundle: None,
    };
    validate_current_journal_source(inspect, WORKSPACE_ID, source_run).unwrap();
    let frozen = business.freeze(freeze_request(vec![weekly_period.into()])).unwrap();
    let frozen_before = serde_json::to_value(&frozen).unwrap();
    assert_eq!(frozen.journals.len(), 1);

    let mut delete = request("weekly_journals", "delete", Some(weekly_period), None, None);
    delete.expected_modified_at_unix_ms = Some(2000);
    delete.source_refs.clear();
    let deleted = store.mutate_business(WORKSPACE_ID, "formal-source-delete", &delete).unwrap();
    assert_eq!(deleted.disposition, "deleted");
    assert_eq!(history(inspect), before_history, "business deletion never rewinds completion or source progress");
    let proof = |inspect: &mut postgres::Client| -> bool {
        inspect.query_one(&format!("SELECT {FORMAL_JOURNAL_SOURCE_DELETED_SQL}
            FROM yichen_xingshi.formal_runs source_run WHERE source_run.run_id=$1"), &[&source_run])
            .unwrap().get(0)
    };
    assert!(proof(inspect));
    inspect.execute("UPDATE yichen_xingshi.formal_runs SET updated_at_unix_ms=$2 WHERE run_id=$1",
        &[&source_run, &(chrono::Utc::now().timestamp_millis() + 1000)]).unwrap();
    assert!(proof(inspect), "later run bookkeeping cannot invalidate the exact deleted-row provenance");
    inspect.execute("UPDATE yichen_xingshi.formal_runs SET updated_at_unix_ms=2000 WHERE run_id=$1", &[&source_run]).unwrap();
    assert_eq!(validate_current_journal_source(inspect, WORKSPACE_ID, source_run).unwrap_err().kind(),
        XingshiFormalErrorKind::Conflict, "a selected source deleted after planning is not an empty successful read");
    assert_eq!(business.freeze(freeze_request(vec![weekly_period.into()])).unwrap_err().kind(),
        XingshiFormalErrorKind::Conflict);
    let empty = business.freeze(freeze_request(vec![])).unwrap();
    assert!(empty.journals.is_empty());
    validate_host_business_bundle(&frozen).unwrap();
    assert_eq!(serde_json::to_value(&frozen).unwrap(), frozen_before,
        "previously frozen source body and its hash remain historical evidence");

    let before: serde_json::Value = inspect.query_one(
        "SELECT before_row_json FROM yichen_xingshi.business_mutation_receipts
         WHERE workspace_id=$1 AND mutation_id='formal-source-delete'", &[&WORKSPACE_ID],
    ).unwrap().get(0);
    for (field, changed) in [("origin_run_id", json!("unrelated-run")),
        ("journal_id", json!("unrelated-journal")), ("revision", json!(2))] {
        let mut mismatched = before.clone();
        mismatched[field] = changed;
        inspect.execute("UPDATE yichen_xingshi.business_mutation_receipts SET before_row_json=$2
            WHERE workspace_id=$1 AND mutation_id='formal-source-delete'", &[&WORKSPACE_ID, &mismatched]).unwrap();
        assert!(!proof(inspect));
        assert_eq!(validate_current_journal_source(inspect, WORKSPACE_ID, source_run).unwrap_err().kind(),
            XingshiFormalErrorKind::StorageIntegrity, "unproved loss must never be silently filtered");
    }
    inspect.execute("UPDATE yichen_xingshi.business_mutation_receipts SET before_row_json=$2
        WHERE workspace_id=$1 AND mutation_id='formal-source-delete'", &[&WORKSPACE_ID, &before]).unwrap();
    inspect.execute("INSERT INTO yichen_xingshi.business_mutation_receipts
        SELECT workspace_id,'isolated-later-mutation',request_sha256,dataset,'update',record_id,'updated',
               before_revision,before_revision+1,request_json,before_row_json,
               result_json || '{\"action\":\"update\",\"disposition\":\"updated\"}'::jsonb,created_at_unix_ms-1
        FROM yichen_xingshi.business_mutation_receipts
        WHERE workspace_id=$1 AND mutation_id='formal-source-delete'", &[&WORKSPACE_ID]).unwrap();
    assert!(!proof(inspect), "a later business result supersedes an older delete proof");
    inspect.execute("DELETE FROM yichen_xingshi.business_mutation_receipts
        WHERE workspace_id=$1 AND mutation_id='isolated-later-mutation'", &[&WORKSPACE_ID]).unwrap();
    inspect.execute("INSERT INTO yichen_xingshi.row_restore_receipts
        (restore_attempt_id,workspace_id,backup_id,source_run_id,period_key,backup_created_at_unix_ms,
         expected_manifest_sha256,table_name,target_key_sha256,target_key_json,source_row_key,
         expected_current_state,result_disposition,error_code,request_sha256,restored_at_unix_ms)
        SELECT 'isolated-later-restore',workspace_id,'backup','backup-source','2026-08',1000,
               repeat('e',64),dataset,repeat('f',64),jsonb_build_object('journal_id',record_id),record_id,
               'absent','row_error','isolated.restore_error',repeat('d',64),created_at_unix_ms+1
        FROM yichen_xingshi.business_mutation_receipts
        WHERE workspace_id=$1 AND mutation_id='formal-source-delete'", &[&WORKSPACE_ID]).unwrap();
    assert!(!proof(inspect), "restored or restore-error state cannot reuse a previous delete as absence proof");
    assert_eq!(validate_current_journal_source(inspect, WORKSPACE_ID, source_run).unwrap_err().kind(),
        XingshiFormalErrorKind::StorageIntegrity);
    inspect.execute("DELETE FROM yichen_xingshi.row_restore_receipts
        WHERE restore_attempt_id='isolated-later-restore'", &[]).unwrap();
    let now = chrono::Utc::now().timestamp_millis() as u64;
    store.maintain_expired_history(WORKSPACE_ID, now + XINGSHI_HISTORY_RETENTION_MS + 1000).unwrap();
    let marker: serde_json::Value = inspect.query_one(
        "SELECT before_row_json FROM yichen_xingshi.business_mutation_receipts
         WHERE workspace_id=$1 AND mutation_id='formal-source-delete'", &[&WORKSPACE_ID],
    ).unwrap().get(0);
    assert_eq!(marker, json!({"history_payload_pruned":true,"origin_run_id":source_run,
        "journal_id":weekly_period,"revision":1}));
    assert!(proof(inspect));
    assert_eq!(store.maintain_expired_history(WORKSPACE_ID,
        now + XINGSHI_HISTORY_RETENTION_MS + 2000).unwrap().business_mutation_receipts_pruned, 0);
    assert_eq!(store.mutate_business(WORKSPACE_ID, "formal-source-delete", &delete).unwrap(), deleted,
        "body retention cannot invalidate the original mutation's idempotent receipt");
    assert_eq!(history(inspect), before_history);
    assert_eq!(serde_json::to_value(&frozen).unwrap(), frozen_before);
}
