use std::{fs, path::PathBuf, sync::{atomic::{AtomicU64, Ordering}, mpsc}, thread, time::{Duration, Instant}};

use serde_json::json;
use yichen_contracts::{ExternalIndexV2DeleteRequest, ExternalIndexV2Entry, ExternalIndexV2ImportCandidate,
    ExternalIndexV2ImportRequest, ExternalIndexV2ListRequest, ExternalIndexV2MergeRequest,
    ExternalIndexV2SplitRequest, ExternalIndexV2UpdateEntryRequest, ExternalIndexV2UsagePipeline};
use yichen_postgres_runtime::{BootstrapCredential, DatabaseTarget, PostgresClusterInitializer,
    PostgresProcessManager, WorkspaceDatabaseKey};
use yichen_runtime::StopReason;
use yichen_resource::external_collection::{BILIBILI_MODULE_ID, MODULE_WEB_PAGE,
    PostgresExternalCollectionStore, external_collection_migration_set};

const OWNER: &str = "external-boundary-test";
static NEXT: AtomicU64 = AtomicU64::new(0);

fn fixture() -> (PostgresProcessManager, WorkspaceDatabaseKey) {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("prepared PG runtime"));
    let scratch = PathBuf::from(std::env::var_os("YICHEN_ARTIFACT_OUTPUT").expect("managed scratch"));
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let scratch = scratch.canonicalize().unwrap();
    assert!(scratch.starts_with(workspace.join(".tmp").join("managed-runs")));
    let root = scratch.join(format!("external-boundary-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    fs::create_dir(&root).unwrap();
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("e".repeat(64)).unwrap();
    PostgresClusterInitializer::new(&runtime, &cluster).unwrap().initialize(&credential).unwrap();
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
    manager.start().unwrap();
    let key = WorkspaceDatabaseKey::new("d".repeat(32)).unwrap();
    let catalog = manager.database_catalog().unwrap();
    catalog.ensure_workspace_database(&key).unwrap();
    catalog.apply_migrations(&DatabaseTarget::workspace(&key), &external_collection_migration_set().unwrap()).unwrap();
    (manager, key)
}

fn request(module_id: &str, remote_id: &str, url: &str) -> ExternalIndexV2ImportRequest {
    let (kind, pipeline) = if module_id == MODULE_WEB_PAGE {
        ("web_page", ExternalIndexV2UsagePipeline::Web)
    } else {
        ("video", ExternalIndexV2UsagePipeline::Video)
    };
    ExternalIndexV2ImportRequest { module_id: module_id.into(), candidates: vec![ExternalIndexV2ImportCandidate {
        resource_kind: kind.into(), remote_provider: None, remote_id: remote_id.into(), canonical_url: Some(url.into()),
        mechanical_name: remote_id.into(), source_fields: json!({"title": remote_id}), usage_pipeline: pipeline, remote_status: "active".into(),
    }] }
}

fn global(store: &PostgresExternalCollectionStore) -> Vec<ExternalIndexV2Entry> {
    store.external_index_v2_list_view(OWNER, &ExternalIndexV2ListRequest {
        module_id: None, remote_provider: None, parent_module_resource_id: None, after_module_resource_id: None,
        query: None, include_total: Some(true), limit: 10,
    }).unwrap().entries
}

#[test]
#[ignore = "requires packaged PostgreSQL and managed scratch"]
fn projection_failure_never_commits_source_or_hides_untouched_packages() {
    let (mut manager, key) = fixture();
    let target = DatabaseTarget::workspace(&key);
    let catalog = manager.database_catalog().unwrap();
    let mut inject = catalog.connect(&target).unwrap();
    let store = PostgresExternalCollectionStore::new(catalog.connect(&target).unwrap());
    for request in [request(BILIBILI_MODULE_ID, "keep-bili", "https://example.test/keep-bili"),
            request(MODULE_WEB_PAGE, "keep-web", "https://example.test/keep-web")] {
        assert_eq!(store.external_index_v2_import(OWNER, &request).unwrap().created.len(), 1);
    }
    inject.batch_execute("ALTER TABLE yichen_resource.external_index_aggregate_v2 ADD CONSTRAINT test_projection_fault CHECK (remote_id <> 'projection-failure');").unwrap();
    let result = store.external_index_v2_import(OWNER, &request(BILIBILI_MODULE_ID, "projection-failure", "https://example.test/fail"));
    drop(store);
    drop(inject);
    drop(catalog);
    manager.stop(StopReason::ApplicationShutdown).unwrap();
    manager.start().unwrap();
    let catalog = manager.database_catalog().unwrap();
    let raw_count: i64 = catalog.connect(&target).unwrap().query_one("SELECT count(*) FROM yichen_resource.external_index_entries_v2 WHERE owner_id=$1 AND remote_id='projection-failure'", &[&OWNER]).unwrap().get(0);
    let cold = PostgresExternalCollectionStore::new(catalog.connect(&target).unwrap());
    let remaining: Vec<_> = global(&cold).into_iter().map(|entry| entry.remote_id).collect();
    assert_eq!((result.is_err(), raw_count, remaining), (true, 0, vec!["keep-bili".to_owned(), "keep-web".to_owned()]));
}

#[test]
#[ignore = "requires packaged PostgreSQL and managed scratch"]
fn stale_delete_cannot_remove_a_reimported_package() {
    let (manager, key) = fixture();
    let target = DatabaseTarget::workspace(&key);
    let store = PostgresExternalCollectionStore::new(manager.database_catalog().unwrap().connect(&target).unwrap());
    let url = "https://example.test/reimport";
    let original = store.external_index_v2_import(OWNER, &request(BILIBILI_MODULE_ID, "before", url)).unwrap().created.remove(0);
    let current = store.external_index_v2_import(OWNER, &request(BILIBILI_MODULE_ID, "after", url)).unwrap().existing.remove(0);
    assert_eq!(current.module_resource_id, original.module_resource_id);
    assert_eq!(current.row_revision, original.row_revision + 1);
    let result = store.external_index_v2_delete(OWNER, &delete_request(&original));
    assert_eq!(global(&store).first().map(|entry| entry.remote_id.as_str()), Some("after"));
    assert_eq!(result.unwrap_err().kind(), yichen_resource::external_collection::ExternalCollectionErrorKind::RevisionConflict);
    for (remote, birth, revision) in [
        ("another-remote", current.created_at_unix_ms, current.row_revision),
        (&current.remote_id, current.created_at_unix_ms + 1, current.row_revision),
        (&current.remote_id, current.created_at_unix_ms, current.row_revision + 1),
    ] {
        let mut request = delete_request(&current);
        request.expected_remote_id = remote.into();
        request.expected_created_at_unix_ms = birth;
        request.expected_row_revision = revision;
        assert_eq!(store.external_index_v2_delete(OWNER, &request).unwrap_err().kind(),
            yichen_resource::external_collection::ExternalCollectionErrorKind::RevisionConflict);
    }
    assert_eq!(store.external_index_v2_delete(OWNER, &delete_request(&current)).unwrap(), 1);
    assert!(global(&store).is_empty());
}

#[test]
fn legacy_external_delete_request_without_identity_is_rejected() {
    assert!(serde_json::from_value::<ExternalIndexV2DeleteRequest>(json!({
        "module_id": BILIBILI_MODULE_ID, "module_resource_id": 1
    })).is_err());
}

#[test]
#[ignore = "requires packaged PostgreSQL and managed scratch"]
fn large_external_page_probes_only_keyed_members_and_cancels_advisory_lock_wait() {
    let (manager, key) = fixture();
    let target = DatabaseTarget::workspace(&key);
    let catalog = manager.database_catalog().unwrap();
    let mut admin = catalog.connect(&target).unwrap();
    let store = PostgresExternalCollectionStore::new(catalog.connect(&target).unwrap());
    admin.execute(
        "INSERT INTO yichen_resource.external_index_entries_v2
            (owner_id,module_id,module_resource_id,role,module_resource_kind,remote_id,mechanical_name,
             source_fields_json,usage_pipeline,parent_module_id,parent_module_resource_id,
             remote_status,row_revision,created_at_unix_ms,updated_at_unix_ms)
         SELECT $1,$2,k,CASE WHEN k<=50000 THEN 'package' ELSE 'item' END,'video',
            'remote-'||k,'entry-'||k,jsonb_build_object('transcript','body-'||k),'external.video',
            CASE WHEN k>50000 THEN $2 END, CASE WHEN k=50001 THEN 1 WHEN k>50001 THEN 2 END,
            'active',1,1,1 FROM generate_series(1,50066) AS keys(k)",
        &[&OWNER, &BILIBILI_MODULE_ID],
    ).unwrap();
    admin.batch_execute("ANALYZE yichen_resource.external_index_entries_v2").unwrap();
    let mut request = ExternalIndexV2ListRequest { module_id: Some(BILIBILI_MODULE_ID.into()),
        remote_provider: None, parent_module_resource_id: None, after_module_resource_id: None,
        query: None, include_total: Some(false), limit: 20 };
    let mut pages = Vec::new();
    let mut hints = Vec::new();
    let first = store.external_index_v2_list_view(OWNER, &request).unwrap();
    assert_eq!(first.entries.len(), 20);
    for _ in 0..20 {
        let started = Instant::now();
        let page = store.external_index_v2_list_view(OWNER, &request).unwrap();
        pages.push(started.elapsed());
        let started = Instant::now();
        let subjects = store.external_index_v2_knowledge_subjects(OWNER, &page.entries).unwrap();
        hints.push(started.elapsed());
        assert_eq!(subjects.len(), 20);
        assert_eq!(subjects[0].leaves.as_ref().unwrap().as_slice(), &[(50_001, json!({"transcript":"body-50001"}))]);
        assert!(subjects[1].leaves.is_none(), "65 leaves must not report a definitive status");
        assert!(subjects[2..].iter().all(|s| s.leaves.as_ref().is_some_and(Vec::is_empty)));
    }
    request.after_module_resource_id = first.next_after_module_resource_id;
    assert_eq!(store.external_index_v2_list_view(OWNER, &request).unwrap().entries[0].module_resource_id, 21);
    let mut stale = first.entries[0].clone();
    stale.row_revision += 1;
    assert!(store.external_index_v2_knowledge_subjects(OWNER, &[stale]).unwrap().is_empty());
    pages.sort_unstable();
    hints.sort_unstable();
    let old_at = Instant::now();
    let old_rows = store.external_index_v2_list_all_for_logic(OWNER, BILIBILI_MODULE_ID);
    let old_elapsed = old_at.elapsed();
    eprintln!("synthetic 50066 rows: page p95 {:?}; advisory p95 {:?} (upper bound on store mutex); old whole module {:?}, rows/result {:?}",
        pages[18], hints[18], old_elapsed, old_rows.as_ref().map(Vec::len).map_err(|e| e.kind()));

    let (failed, timeout) = thread::scope(|scope| {
        admin.batch_execute("BEGIN; LOCK TABLE yichen_resource.external_index_entries_v2 IN ACCESS EXCLUSIVE MODE;").unwrap();
        let (send, recv) = mpsc::channel();
        let (store, entries) = (&store, &first.entries);
        scope.spawn(move || {
            let blocked = Instant::now();
            let failed = store.external_index_v2_knowledge_subjects(OWNER, entries).is_err();
            let _ = send.send((failed, blocked.elapsed()));
        });
        let outcome = recv.recv_timeout(Duration::from_secs(4));
        admin.batch_execute("ROLLBACK").unwrap();
        outcome.expect("advisory deadline must fire before releasing the conflicting lock")
    });
    assert!(failed, "advisory read should fail while the conflicting lock is held");
    assert_eq!(store.external_index_v2_knowledge_subjects(OWNER, &first.entries).unwrap().len(), 20);

    admin.batch_execute("ALTER TABLE yichen_resource.external_index_module_state_v2 RENAME TO test_unavailable_module_state").unwrap();
    request.include_total = Some(true);
    let page = store.external_index_v2_list_view(OWNER, &request).unwrap();
    assert_eq!(page.entries.len(), 20);
    assert_eq!(page.module_status[0].status, "unknown");
    assert_eq!(page.module_status[0].error_code.as_deref(), Some("resource.external_index.state_unavailable"));
    eprintln!("Cancelled advisory lock wait in {timeout:?}; next request and status-failure page survived");
}

fn delete_request(entry: &ExternalIndexV2Entry) -> ExternalIndexV2DeleteRequest {
    ExternalIndexV2DeleteRequest { module_id: entry.module_id.clone(), module_resource_id: entry.module_resource_id,
        expected_remote_id: entry.remote_id.clone(), expected_created_at_unix_ms: entry.created_at_unix_ms,
        expected_row_revision: entry.row_revision }
}

fn module_page(parent: Option<u64>) -> ExternalIndexV2ListRequest {
    ExternalIndexV2ListRequest {
        module_id: Some(BILIBILI_MODULE_ID.into()), remote_provider: None,
        parent_module_resource_id: parent, after_module_resource_id: None,
        query: None, include_total: Some(true), limit: 100,
    }
}

#[test]
#[ignore = "requires packaged PostgreSQL and managed scratch"]
fn quarantine_tail_keeps_unprocessed_good_rows_reachable_and_bounds_the_snapshot() {
    let (manager, key) = fixture();
    let target = DatabaseTarget::workspace(&key);
    let catalog = manager.database_catalog().unwrap();
    let mut admin = catalog.connect(&target).unwrap();
    let store = PostgresExternalCollectionStore::new(catalog.connect(&target).unwrap());
    admin.execute(
        r#"INSERT INTO yichen_resource.external_index_entries_v2
            (owner_id,module_id,module_resource_id,role,module_resource_kind,remote_id,mechanical_name,
             source_fields_json,user_content_json,usage_pipeline,remote_status,row_revision,
             created_at_unix_ms,updated_at_unix_ms)
         SELECT $1,$2,k,'package','video','remote-'||k,'entry-'||k,'{}'::jsonb,
            CASE WHEN k<=1024 THEN '{"author":9}'::jsonb ELSE '{}'::jsonb END,
            'external.video','active',1,1,1 FROM generate_series(1,1030) AS keys(k)"#,
        &[&OWNER, &BILIBILI_MODULE_ID],
    ).unwrap();
    let mut page = module_page(None);
    let first = store.external_index_v2_list_view(OWNER, &page).unwrap();
    assert!(first.entries.is_empty());
    assert_eq!((first.total_count, first.has_more, first.next_after_module_resource_id),
        (Some(6), true, Some(1024)));
    page.after_module_resource_id = first.next_after_module_resource_id;
    let tail = store.external_index_v2_list_view(OWNER, &page).unwrap();
    assert_eq!(tail.entries.iter().map(|e| e.module_resource_id).collect::<Vec<_>>(),
        (1025..=1030).collect::<Vec<_>>());
    assert!(!tail.has_more && tail.next_after_module_resource_id.is_none());

    admin.batch_execute(r#"TRUNCATE yichen_resource.external_index_quarantine_v2;
        UPDATE yichen_resource.external_index_entries_v2 SET user_content_json='{"author":9}'::jsonb
        WHERE module_resource_id=1025"#).unwrap();
    assert_eq!(store.external_index_v2_list_all_for_logic(OWNER, BILIBILI_MODULE_ID).unwrap_err().kind(),
        yichen_resource::external_collection::ExternalCollectionErrorKind::StorageIntegrity);
    let quarantined: i64 = admin.query_one(
        "SELECT count(*) FROM yichen_resource.external_index_quarantine_v2", &[]).unwrap().get(0);
    assert_eq!(quarantined, 1024);
    let remaining = store.external_index_v2_list_all_for_logic(OWNER, BILIBILI_MODULE_ID).unwrap();
    assert_eq!(remaining.len(), 5);
    assert_eq!(remaining[0].module_resource_id, 1026);
}

fn merged(store: &PostgresExternalCollectionStore) -> Vec<ExternalIndexV2Entry> {
    let package_ids = ["one", "two"].into_iter().map(|name| {
        store.external_index_v2_import(OWNER,
            &request(BILIBILI_MODULE_ID, name, &format!("https://example.test/{name}")))
            .unwrap().created[0].module_resource_id
    }).collect();
    store.external_index_v2_merge(OWNER, &ExternalIndexV2MergeRequest {
        module_id: BILIBILI_MODULE_ID.into(), package_ids, new_name: "merged".into(),
    }).unwrap().entries
}

#[test]
#[ignore = "requires packaged PostgreSQL and managed scratch"]
fn quarantined_child_prevents_complete_or_empty_knowledge_verdict() {
    let (manager, key) = fixture();
    let target = DatabaseTarget::workspace(&key);
    let catalog = manager.database_catalog().unwrap();
    let mut admin = catalog.connect(&target).unwrap();
    let store = PostgresExternalCollectionStore::new(catalog.connect(&target).unwrap());
    let entries = merged(&store);
    let subjects = || store.external_index_v2_knowledge_subjects(OWNER, &entries[..1]).unwrap();
    assert_eq!(subjects()[0].leaves.as_ref().unwrap().len(), 2);
    let page = module_page(Some(entries[0].module_resource_id));
    for (idx, entry) in entries[1..].iter().enumerate() {
        admin.execute(r#"UPDATE yichen_resource.external_index_entries_v2
                SET user_content_json='{"author":9}'::jsonb
                WHERE owner_id=$1 AND module_id=$2 AND module_resource_id=$3"#,
            &[&OWNER, &BILIBILI_MODULE_ID, &(entry.module_resource_id as i64)]).unwrap();
        assert_eq!(store.external_index_v2_list_view(OWNER, &page).unwrap().entries.len(), 1 - idx);
        assert!(subjects()[0].leaves.is_none(), "quarantine cannot prove any definitive status");
    }
}

#[test]
#[ignore = "requires packaged PostgreSQL and managed scratch"]
fn stale_nested_delete_cannot_remove_newly_edited_or_reimported_members() {
    let (manager, key) = fixture();
    let target = DatabaseTarget::workspace(&key);
    let store = PostgresExternalCollectionStore::new(manager.database_catalog().unwrap().connect(&target).unwrap());
    let entries = merged(&store);
    let package = &entries[0];
    let current = || global(&store).into_iter().find(|e| e.module_resource_id == package.module_resource_id).unwrap();
    let reject = |prior: &ExternalIndexV2Entry| {
        assert_eq!(store.external_index_v2_delete(OWNER, &delete_request(prior)).unwrap_err().kind(),
            yichen_resource::external_collection::ExternalCollectionErrorKind::RevisionConflict);
        let fresh = current();
        assert_eq!(fresh.row_revision, prior.row_revision + 1);
        assert_eq!(store.external_index_v2_knowledge_subjects(OWNER, std::slice::from_ref(prior)).unwrap().len(), 0);
        fresh
    };
    let mut replace = request(BILIBILI_MODULE_ID, "one-v2", "https://example.test/one");
    replace.candidates.extend(request(BILIBILI_MODULE_ID, "two-v2", "https://example.test/two").candidates);
    let replaced = store.external_index_v2_import(OWNER, &replace).unwrap().existing;
    assert_eq!(replaced.len(), 2);
    let after_import = reject(package);
    let edited = store.external_index_v2_update(OWNER, &ExternalIndexV2UpdateEntryRequest {
        module_id: BILIBILI_MODULE_ID.into(), module_resource_id: replaced[0].module_resource_id,
        expected_row_revision: replaced[0].row_revision, user_display_name: Some("edited".into()), user_content: None,
    }).unwrap().entry;
    let after_edit = reject(&after_import);
    let split = store.external_index_v2_split(OWNER, &ExternalIndexV2SplitRequest {
        module_id: BILIBILI_MODULE_ID.into(), package_module_resource_id: package.module_resource_id,
        item_ids: vec![edited.module_resource_id],
    }).unwrap();
    let after_split = reject(&after_edit);
    assert_eq!(after_split.row_revision, split.entries[0].row_revision);
    let duplicate = store.external_index_v2_merge(OWNER, &ExternalIndexV2MergeRequest {
        module_id: BILIBILI_MODULE_ID.into(), package_ids: vec![edited.module_resource_id; 2], new_name: "duplicate".into(),
    });
    assert!(duplicate.is_err());
    assert_eq!(store.external_index_v2_delete(OWNER, &delete_request(&after_split)).unwrap(), 2);
    let unaffected = global(&store);
    assert_eq!(unaffected.len(), 1);
    assert_eq!(unaffected[0].user_display_name.as_deref(), Some("edited"));
}
