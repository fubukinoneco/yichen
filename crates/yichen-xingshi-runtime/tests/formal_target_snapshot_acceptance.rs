use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use postgres::Client;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_xingshi_runtime::{
    FormalRelationshipAccountFreezeRequest, FormalRelationshipSnapshotEntry, FormalTaskKind,
    PostgresXingshiFormalStore, RuntimeBusinessQueryRequest, XingshiFormalError,
    XingshiFormalErrorKind, formal_target_artifact_json_size,
};

static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);
const WORKSPACE: &str = "formal-target-snapshot-main";
const LOOKUP_WORKSPACE: &str = "formal-target-snapshot-lookup";
const ROWS: i64 = 10_007;

fn seed_people(client: &mut Client, workspace: &str, rows: i64) {
    client.execute(
        "INSERT INTO yichen_xingshi.relationship_person_identity_registry
         (workspace_id, person_id, identity_kind, lifecycle_status, created_at_unix_ms)
         SELECT $1, 'person-' || lpad(sequence::text, 5, '0'), 'current', 'active', 1
         FROM generate_series(1, $2::bigint) AS sequence",
        &[&workspace, &rows],
    ).expect("seed stable person identities");
    client.execute(
        "INSERT INTO yichen_xingshi.relationship_records
         (workspace_id, record_id, person_id, occurred_week, source_refs_json,
          revision, created_at_unix_ms, updated_at_unix_ms,
          objective_identity_attributes_json, channel_identity_index_json,
          objective_relationships_json, subjective_relationships_json,
          subjective_affinity, knowledge_and_experiences_json, long_term_summary,
          creation_provenance_kind, creation_bootstrap_ref)
         SELECT $1, 'record-' || lpad(sequence::text, 5, '0'),
                'person-' || lpad(sequence::text, 5, '0'), '2026-W41', '[\"fixture\"]'::jsonb,
                1, 1, 1, jsonb_build_object('real_name', 'name-' || sequence::text),
                jsonb_build_object('account-' || lpad(sequence::text, 5, '0'),
                                  'value-' || lpad(sequence::text, 5, '0')),
                '[]'::jsonb, '[]'::jsonb, 0, '[]'::jsonb, 'A valid summary.',
                'system_bootstrap', lpad(to_hex(sequence), 64, '0')
         FROM generate_series(1, $2::bigint) AS sequence",
        &[&workspace, &rows],
    ).expect("seed authoritative relationships without account binding repairs");
}

fn restore_error(client: &mut Client, dataset: &str, target_key: Value) {
    let hash = format!("{:x}", Sha256::digest(serde_json::to_vec(&target_key).expect("target key")));
    client.execute(
        "INSERT INTO yichen_xingshi.restore_row_errors
         (workspace_id, table_name, target_key_sha256, target_key_json,
          source_row_key, source_kind, source_id, operation, error_code, source_row_json,
          created_at_unix_ms, updated_at_unix_ms)
         VALUES ($1, $2, $3, $4, 'fixture-row', 'baseline', 'fixture-backup',
                 'snapshot', 'test.restore_invalid', '{}'::jsonb, 1, 1)",
        &[&WORKSPACE, &dataset, &hash, &target_key],
    ).expect("seed restore-error logical row");
}

fn lookup(account_key: &str, account_value: &str, names: Vec<String>) -> FormalRelationshipAccountFreezeRequest {
    FormalRelationshipAccountFreezeRequest {
        account_key: account_key.to_owned(), account_value: account_value.to_owned(),
        observed_names: names, max_name_candidates: 32,
    }
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime; uses a fresh isolated cluster"]
fn formal_target_snapshot_is_complete_consistent_and_read_only() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME")
        .expect("YICHEN_POSTGRES_RUNTIME is required for this opt-in acceptance test"))
        .canonicalize().expect("PostgreSQL runtime");
    let root = std::env::temp_dir().join(format!("yichen-formal-target-snapshot-{}-{}",
        std::process::id(), TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)));
    fs::create_dir(&root).expect("new isolated temporary test root");
    let root = root.canonicalize().expect("canonical isolated root");
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("b".repeat(64)).expect("isolated credential");
    PostgresClusterInitializer::new(&runtime, &cluster).expect("initializer")
        .initialize(&credential).expect("initialize isolated cluster");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start isolated cluster");
    let catalog = manager.database_catalog().expect("catalog");
    let key = WorkspaceDatabaseKey::new("c".repeat(32)).expect("database key");
    let target = DatabaseTarget::workspace(&key);
    catalog.ensure_workspace_database(&key).expect("isolated database");
    catalog.apply_migrations(&target, &yichen_xingshi_runtime::xingshi_formal_migration_set()
        .expect("formal migrations")).expect("apply formal schema");
    let mut writer = catalog.connect(&target).expect("independent writer");
    seed_people(&mut writer, WORKSPACE, ROWS);
    seed_people(&mut writer, LOOKUP_WORKSPACE, 40);
    writer.execute(
        "UPDATE yichen_xingshi.relationship_records
         SET objective_identity_attributes_json = objective_identity_attributes_json ||
             (SELECT jsonb_object_agg('detail-' || sequence::text, repeat('v', 2048))
              FROM generate_series(1, 30) AS sequence), temporary_notes = repeat('n', 60000)
         WHERE workspace_id = $1 AND record_id = 'record-00001'",
        &[&WORKSPACE],
    ).expect("legal relationship larger than a model query page");
    writer.execute(
        "INSERT INTO yichen_xingshi.event_records
         (workspace_id, record_id, summary, occurred_week, source_refs_json,
          revision, created_at_unix_ms, updated_at_unix_ms)
         SELECT $1, 'event-' || lpad(sequence::text, 5, '0'),
                CASE WHEN sequence = 3 THEN repeat('s', 2048) ELSE 'summary-' || sequence::text END,
                '2026-W41', '[\"fixture\"]'::jsonb, 7, 1, 7
         FROM generate_series(1, $2::bigint) AS sequence",
        &[&WORKSPACE, &ROWS],
    ).expect("more than ten thousand events");
    writer.execute(
        "INSERT INTO yichen_xingshi.social_organizations
         (workspace_id, organization_id, organization_kind, title, perception,
          revision, created_at_unix_ms, updated_at_unix_ms, source_refs_json)
         SELECT $1, 'org-' || lpad(sequence::text, 5, '0'), 'test', 'title-' || sequence::text,
                repeat('p', 1024), 7, 1, 7, '[\"fixture\"]'::jsonb
         FROM generate_series(1, $2::bigint) AS sequence",
        &[&WORKSPACE, &ROWS],
    ).expect("more than ten thousand organizations");
    writer.execute(
        "INSERT INTO yichen_xingshi.social_organization_memberships
         (workspace_id, organization_id, person_record_id, relation_label, notes,
          created_at_unix_ms, updated_at_unix_ms, source_refs_json)
         SELECT $1, 'org-' || lpad(sequence::text, 5, '0'),
                'record-' || lpad(sequence::text, 5, '0'), 'member', repeat('n', 2048),
                1, 7, '[\"fixture\"]'::jsonb
         FROM generate_series(1, $2::bigint) AS sequence",
        &[&WORKSPACE, &ROWS],
    ).expect("more than ten thousand memberships");
    restore_error(&mut writer, "event_records", json!({"record_id": "event-00000"}));
    restore_error(&mut writer, "event_records", json!({"record_id": "event-00001"}));
    restore_error(&mut writer, "social_organizations", json!({"organization_id": "org-00002"}));
    restore_error(&mut writer, "social_organization_memberships",
        json!({"organization_id": "org-00002", "person_record_id": "record-00002"}));
    let store = PostgresXingshiFormalStore::new(catalog.connect(&target).expect("snapshot connection"));
    let events = store.freeze_formal_task_targets::<XingshiFormalError>(
        WORKSPACE, FormalTaskKind::DailyEvent, &[], |_| panic!("event task has no relationship targets"),
    ).expect("complete event snapshot").expect("event material");
    let rows = events["events"].as_array().expect("events");
    assert_eq!(rows.len(), ROWS as usize + 1);
    assert_eq!(rows[0]["record_id"], "event-00000");
    assert_eq!(rows[0]["record_kind"], "restore_error");
    assert_eq!(rows[1]["record_id"], "event-00001");
    assert_eq!(rows[1]["record_kind"], "restore_error");
    assert_eq!(rows[2]["revision"], 7);
    assert_eq!(rows[3]["summary"].as_str().expect("narrow summary").len(), 1024);

    let accounts = [lookup("account-00001", "value-00001", vec!["name-1".to_owned()])];
    let mut people = 0;
    let mut wrote_concurrently = false;
    let mut matched_revision = None;
    let tables = store.freeze_formal_task_targets::<XingshiFormalError>(
        WORKSPACE, FormalTaskKind::DailyRelationshipAndOrganization, &accounts,
        |entry| {
            match entry {
                FormalRelationshipSnapshotEntry::CurrentRecord(record) => {
                    people += 1;
                    assert_eq!(record.revision, 1);
                    if record.record_id == "record-00001" {
                        assert!(serde_json::to_vec(&record).expect("large relationship row").len() > 40_960);
                        assert_eq!(record.temporary_notes.as_ref().expect("complete notes").len(), 60_000);
                        let mut change = writer.transaction().expect("concurrent writer transaction");
                        change.execute(
                            "UPDATE yichen_xingshi.relationship_records
                             SET revision = 2, updated_at_unix_ms = 2,
                                 channel_identity_index_json = '{\"account-00001\":\"changed-value\"}'::jsonb
                             WHERE workspace_id = $1 AND record_id = 'record-00001'", &[&WORKSPACE],
                        ).expect("concurrent identity change");
                        change.execute(
                            "UPDATE yichen_xingshi.social_organizations SET revision = 8, updated_at_unix_ms = 8,
                                 title = 'changed-title' WHERE workspace_id = $1 AND organization_id = 'org-00001'",
                            &[&WORKSPACE],
                        ).expect("concurrent organization change");
                        change.execute(
                            "UPDATE yichen_xingshi.social_organization_memberships SET updated_at_unix_ms = 8,
                                 relation_label = 'changed-member' WHERE workspace_id = $1 AND organization_id = 'org-00001'",
                            &[&WORKSPACE],
                        ).expect("concurrent membership change");
                        change.execute(
                            "INSERT INTO yichen_xingshi.relationship_account_bindings
                             (workspace_id, account_key, account_value, record_id, person_id,
                              created_at_unix_ms, updated_at_unix_ms)
                             VALUES ($1, 'account-00001', 'changed-value', 'record-00001', 'person-00001', 1, 2)",
                            &[&WORKSPACE],
                        ).expect("concurrent binding addition");
                        change.commit().expect("commit concurrent writes while the snapshot is open");
                        wrote_concurrently = true;
                    }
                }
                FormalRelationshipSnapshotEntry::ExternalAccount { request_index, matches } => {
                    assert_eq!(request_index, 0);
                    assert_eq!(matches.exact_account_record_id.as_deref(), Some("record-00001"));
                    matched_revision = Some(matches.records[0].revision);
                    assert_eq!(matches.records[0].channel_identity_index["account-00001"], "value-00001");
                }
            }
            Ok(())
        },
    ).expect("one consistent read-only target snapshot").expect("organization material");
    assert!(wrote_concurrently);
    assert_eq!(people, ROWS as usize);
    assert_eq!(matched_revision, Some(1));
    assert_eq!(tables["organizations"].as_array().expect("organizations").len(), ROWS as usize);
    assert_eq!(tables["organizations"][0]["title"], "title-1");
    assert_eq!(tables["organizations"][0]["revision"], 7);
    assert_eq!(tables["organizations"][0]["perception"].as_str().expect("narrow perception").len(), 512);
    assert_eq!(tables["organizations"][1]["record_kind"], "restore_error");
    let members = tables["organization_memberships"].as_array().expect("memberships");
    assert_eq!(members.len(), ROWS as usize);
    assert_eq!(members[0]["relation_label"], "member");
    assert_eq!(members[0]["updated_at_unix_ms"], 7);
    assert_eq!(members[0]["notes"].as_str().expect("narrow member notes").len(), 1024);
    assert!(formal_target_artifact_json_size(&members[0]).expect("legal large membership") > 40_960);
    assert_eq!(members[1]["record_kind"], "restore_error");

    let no_binding = [lookup("account-00001", "value-00001", vec![])];
    store.freeze_formal_task_targets::<XingshiFormalError>(
        LOOKUP_WORKSPACE, FormalTaskKind::DailyRelationshipAndOrganization, &no_binding,
        |entry| {
            if let FormalRelationshipSnapshotEntry::ExternalAccount { matches, .. } = entry {
                assert_eq!(matches.exact_account_record_id.as_deref(), Some("record-00001"));
            }
            Ok(())
        },
    ).expect("embedded account match must not write a repair binding");
    let binding_count: i64 = writer.query_one(
        "SELECT count(*) FROM yichen_xingshi.relationship_account_bindings WHERE workspace_id = $1",
        &[&LOOKUP_WORKSPACE],
    ).expect("inspect untouched bindings").get(0);
    assert_eq!(binding_count, 0);
    let incompatible = [lookup("account-00001", "different", vec![])];
    let error = store.freeze_formal_task_targets::<XingshiFormalError>(
        LOOKUP_WORKSPACE, FormalTaskKind::DailyRelationshipAndOrganization, &incompatible, |_| Ok(()),
    ).expect_err("embedded value conflicts are preserved");
    assert_eq!(error.kind(), XingshiFormalErrorKind::Conflict);
    writer.execute(
        "INSERT INTO yichen_xingshi.relationship_account_bindings
         (workspace_id, account_key, account_value, record_id, person_id,
          created_at_unix_ms, updated_at_unix_ms)
         VALUES ($1, 'bound-account', 'bound-value', 'record-00001', 'person-00001', 1, 1)",
        &[&LOOKUP_WORKSPACE],
    ).expect("seed an exact projection binding");
    let exact = [lookup("bound-account", "bound-value", vec![])];
    store.freeze_formal_task_targets::<XingshiFormalError>(
        LOOKUP_WORKSPACE, FormalTaskKind::DailyRelationshipAndOrganization, &exact,
        |entry| {
            if let FormalRelationshipSnapshotEntry::ExternalAccount { matches, .. } = entry {
                assert_eq!(matches.exact_account_record_id.as_deref(), Some("record-00001"));
            }
            Ok(())
        },
    ).expect("exact projection binding lookup remains authoritative");
    let bad_exact = [lookup("bound-account", "incompatible-value", vec![])];
    assert_eq!(store.freeze_formal_task_targets::<XingshiFormalError>(
        LOOKUP_WORKSPACE, FormalTaskKind::DailyRelationshipAndOrganization, &bad_exact, |_| Ok(()),
    ).expect_err("exact projection account-value mismatch remains an integrity failure").kind(),
        XingshiFormalErrorKind::StorageIntegrity);
    for max_name_candidates in [0, 33] {
        let invalid = [FormalRelationshipAccountFreezeRequest { max_name_candidates, ..exact[0].clone() }];
        assert_eq!(store.freeze_formal_task_targets::<XingshiFormalError>(
            LOOKUP_WORKSPACE, FormalTaskKind::DailyRelationshipAndOrganization, &invalid, |_| Ok(()),
        ).expect_err("ordinary name-result limit validation remains unchanged").kind(),
            XingshiFormalErrorKind::InvalidRequest);
    }
    writer.execute(
        "UPDATE yichen_xingshi.relationship_records SET objective_identity_attributes_json = '{\"real_name\":\"shared-name\"}'::jsonb
         WHERE workspace_id = $1 AND record_id <= 'record-00032'", &[&LOOKUP_WORKSPACE],
    ).expect("exactly 32 name candidates");
    let by_name = [lookup("unbound", "unbound", vec!["shared-name".to_owned()])];
    store.freeze_formal_task_targets::<XingshiFormalError>(
        LOOKUP_WORKSPACE, FormalTaskKind::DailyRelationshipAndOrganization, &by_name,
        |entry| {
            if let FormalRelationshipSnapshotEntry::ExternalAccount { matches, .. } = entry {
                assert!(matches.exact_account_record_id.is_none());
                assert_eq!(matches.records.len(), 32);
            }
            Ok(())
        },
    ).expect("32 candidates remain legal");
    writer.execute(
        "UPDATE yichen_xingshi.relationship_records SET objective_identity_attributes_json = '{\"real_name\":\"shared-name\"}'::jsonb
         WHERE workspace_id = $1 AND record_id = 'record-00033'", &[&LOOKUP_WORKSPACE],
    ).expect("33rd ambiguous name candidate");
    assert_eq!(store.freeze_formal_task_targets::<XingshiFormalError>(
        LOOKUP_WORKSPACE, FormalTaskKind::DailyRelationshipAndOrganization, &by_name, |_| Ok(()),
    ).expect_err("33 candidates remain a conflict").kind(), XingshiFormalErrorKind::Conflict);
    let too_many_names = [lookup("unbound", "unbound", vec!["name-1".to_owned(); 49])];
    assert_eq!(store.freeze_formal_task_targets::<XingshiFormalError>(
        LOOKUP_WORKSPACE, FormalTaskKind::DailyRelationshipAndOrganization, &too_many_names, |_| Ok(()),
    ).expect_err("49 pre-deduplication names remain invalid").kind(), XingshiFormalErrorKind::InvalidRequest);
    writer.execute(
        "UPDATE yichen_xingshi.relationship_records SET channel_identity_index_json = '{\"account-00001\":\"value-00001\"}'::jsonb
         WHERE workspace_id = $1 AND record_id = 'record-00002'", &[&LOOKUP_WORKSPACE],
    ).expect("duplicate embedded account");
    assert_eq!(store.freeze_formal_task_targets::<XingshiFormalError>(
        LOOKUP_WORKSPACE, FormalTaskKind::DailyRelationshipAndOrganization, &no_binding, |_| Ok(()),
    ).expect_err("embedded account uniqueness remains mandatory").kind(), XingshiFormalErrorKind::Conflict);
    let public = store.query_business(&RuntimeBusinessQueryRequest {
        workspace_id: WORKSPACE.to_owned(), dataset: "daily_events".to_owned(), query_text: None,
        organization_id: None, activity_scope: None, limit: 50, offset: 2, max_output_bytes: 40_960,
    }).expect("ordinary paging still applies");
    assert!(public["records"][0].get("revision").is_none());
    let public_rows = public["records"].as_array().expect("ordinary records");
    assert!(!public_rows.is_empty() && public_rows.len() <= 50);
    assert_eq!(public["truncated"], true);
    assert_eq!(public["next_offset"], 2 + public_rows.len() as u64);
    assert!(public["output_bytes"].as_u64().expect("bounded output size") <= 40_960);
    let knowledge = store.freeze_formal_task_targets::<XingshiFormalError>(
        WORKSPACE, FormalTaskKind::DailyCognitionAndTemporaryKnowledge, &[], |_| panic!("knowledge has no people targets"),
    ).expect("knowledge snapshot").expect("knowledge collection");
    assert_eq!(knowledge, json!({"temporary_knowledge": []}));
    for kind in [FormalTaskKind::WeeklyJournal,
        FormalTaskKind::MonthlyJournal, FormalTaskKind::YearlyJournal, FormalTaskKind::MonthlyBackup] {
        assert!(store.freeze_formal_task_targets::<XingshiFormalError>(
            WORKSPACE, kind, &[], |_| panic!("unrelated task must not freeze target data"),
        ).expect("no target material for unrelated tasks").is_none());
    }
    drop(store);
    drop(writer);
    manager.stop(StopReason::ApplicationShutdown).expect("stop isolated cluster");
    fs::remove_dir_all(root).expect("remove isolated test cluster");
}
