use std::fs;
use std::path::PathBuf;
use std::sync::Barrier;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::json;
use yichen_contracts::{
    ExternalIndexV2ImportCandidate, ExternalIndexV2ImportRequest, ExternalIndexV2ListRequest,
    ExternalIndexV2UsagePipeline,
};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_resource::external_collection::{
    BILIBILI_MODULE_ID, ExternalCollectEntryRequest, ExternalCollectLinkRequest,
    ExternalCollectionErrorKind, ExternalCollectionSnapshotKind, ExternalCollectionSnapshotRequest,
    ExternalIndexV2RebuildError,
    ExternalEntryRole, ExternalModuleSettingsRecord, ExternalRemoteStatus, MODULE_WEB_PAGE,
    PostgresExternalCollectionStore, SaveExternalModuleSettingsRequest,
    external_collection_migration_set,
};
use yichen_runtime::StopReason;

static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn external_index_v2_manual_rebuild_verifies_and_commits_only_the_failed_partition() {
    use ExternalIndexV2RebuildError as Error;

    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"));
    let root = std::env::temp_dir().join(format!(
        "yichen-external-rebuild-{}-{}",
        std::process::id(),
        TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).expect("create synthetic PG root");
    let cluster = root.canonicalize().expect("canonical root").join("cluster");
    let credential = BootstrapCredential::from_secret("a".repeat(64)).expect("test credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer").initialize(&credential).expect("cluster");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start isolated PG");
    let key = WorkspaceDatabaseKey::new("b".repeat(32)).expect("test key");
    let target = DatabaseTarget::workspace(&key);
    let catalog = manager.database_catalog().expect("catalog");
    catalog.ensure_workspace_database(&key).expect("database");
    catalog.apply_migrations(&target, &external_collection_migration_set().expect("migrations"))
        .expect("apply migrations");
    let store = PostgresExternalCollectionStore::new(catalog.connect(&target).expect("store"));
    let mut sql = catalog.connect(&target).expect("fixture connection");
    const OWNER: &str = "rebuild-owner";
    const MODULE: &str = BILIBILI_MODULE_ID;

    let import = |owner: &str, module: &str, prefix: &str, count: usize| {
        let result = store.external_index_v2_import(owner, &ExternalIndexV2ImportRequest {
            module_id: module.to_owned(),
            candidates: (0..count).map(|number| ExternalIndexV2ImportCandidate {
                resource_kind: "video".to_owned(),
                remote_provider: None,
                remote_id: format!("{prefix}-{number}"),
                canonical_url: Some(format!("https://example.invalid/{prefix}/{number}")),
                mechanical_name: format!("Title {number}"),
                source_fields: json!({"description": "Synthetic source", "value": number}),
                usage_pipeline: ExternalIndexV2UsagePipeline::Video,
                remote_status: "active".to_owned(),
            }).collect(),
        }).expect("import sources");
        assert!(result.skipped.is_empty(), "synthetic import rejected: {:?}", result.skipped);
        result.created
    };
    let packages = import(OWNER, MODULE, "rebuild", 205);
    assert_eq!(packages.len(), 205);
    import(OWNER, MODULE_WEB_PAGE, "other-module", 1);
    import("other-owner", MODULE, "other-owner", 1);
    let merged = store.external_index_v2_merge(OWNER, &yichen_contracts::ExternalIndexV2MergeRequest {
        module_id: MODULE.to_owned(),
        package_ids: packages.iter().take(2).map(|entry| entry.module_resource_id).collect(),
        new_name: "Synthetic bundle".to_owned(),
    }).expect("create package and member rows");
    let root_package = merged.entries.first().expect("new root").module_resource_id as i64;
    let child = packages.first().expect("first member").module_resource_id as i64;
    let last = packages.last().expect("final source").module_resource_id as i64;

    let rebuild = |revision| store.external_index_v2_rebuild_failed_module(OWNER, MODULE, revision, || Ok(()));
    let observe = || store.external_index_v2_observe_error_revision(OWNER, MODULE);
    assert_eq!(observe(), Err(Error::StateChanged));
    assert_eq!(rebuild(1), Err(Error::StateChanged));

    sql.execute(
        "UPDATE yichen_resource.external_index_aggregate_v2 SET user_content_json=jsonb_build_object('author',true) \
         WHERE owner_id=$1 AND module_id=$2 AND module_resource_id=$3",
        &[&OWNER, &MODULE, &last],
    ).expect("damage only the disposable aggregate");
    assert!(store.external_index_v2_sync_module(OWNER, MODULE, 5_000).is_err());
    let revision = observe().expect("actual persisted error from old projection path");
    assert!(revision > 1);
    assert_eq!(
        store.external_index_v2_observe_error_revision("other-owner", MODULE),
        Err(Error::StateChanged),
    );
    assert_eq!(rebuild(revision - 1), Err(Error::StateChanged));

    fn snapshot(sql: &mut postgres::Client, table: &str, other: bool) -> Vec<String> {
        sql.query(
            &format!("SELECT to_jsonb(e)::text FROM yichen_resource.{table} e \
                      WHERE (owner_id='rebuild-owner' AND module_id='bilibili') <> $1 \
                      ORDER BY owner_id,module_id,module_resource_id"),
            &[&other],
        ).expect("snapshot field values").iter().map(|row| row.get(0)).collect()
    }
    const AGGREGATE: &str = "external_index_aggregate_v2";
    const SOURCES: &str = "external_index_entries_v2";
    let originals = snapshot(&mut sql, SOURCES, false);
    let unrelated = snapshot(&mut sql, AGGREGATE, true);
    assert_eq!(originals.len(), 206);
    assert_eq!(unrelated.len(), 2);
    assert!(snapshot(&mut sql, AGGREGATE, false).is_empty());
    let last_content: String = sql.query_one(
        "SELECT user_content_json::text FROM yichen_resource.external_index_entries_v2 \
         WHERE owner_id=$1 AND module_id=$2 AND module_resource_id=$3",
        &[&OWNER, &MODULE, &last],
    ).expect("original editable fields").get(0);

    // A refusal at the final native authority gate occurs after the transaction's writes.
    let mut reached_commit = false;
    assert_eq!(store.external_index_v2_rebuild_failed_module::<()>(OWNER, MODULE, revision, || {
        reached_commit = true;
        Err(())
    }), Err(Error::AuthorityChanged));
    assert!(reached_commit);
    assert!(snapshot(&mut sql, AGGREGATE, false).is_empty());
    assert_eq!(observe(), Ok(revision));

    sql.execute(
        "UPDATE yichen_resource.external_index_entries_v2 SET user_content_json=jsonb_build_object('author',true) \
         WHERE owner_id=$1 AND module_id=$2 AND module_resource_id=$3",
        &[&OWNER, &MODULE, &last],
    ).expect("damage a source in the second batch");
    assert_eq!(rebuild(revision), Err(Error::SourcesInvalid));
    assert!(snapshot(&mut sql, AGGREGATE, false).is_empty());
    assert_eq!(observe(), Ok(revision));
    sql.execute(
        "UPDATE yichen_resource.external_index_entries_v2 SET user_content_json=$4::text::jsonb \
         WHERE owner_id=$1 AND module_id=$2 AND module_resource_id=$3",
        &[&OWNER, &MODULE, &last, &last_content],
    ).expect("restore synthetic source payload");

    sql.execute(
        "UPDATE yichen_resource.external_index_entries_v2 SET parent_module_resource_id=$4 \
         WHERE owner_id=$1 AND module_id=$2 AND module_resource_id=$3",
        &[&OWNER, &MODULE, &child, &i64::MAX],
    ).expect("dangling child source");
    assert_eq!(rebuild(revision), Err(Error::SourcesInvalid));
    sql.execute(
        "UPDATE yichen_resource.external_index_entries_v2 SET parent_module_resource_id=$4 \
         WHERE owner_id=$1 AND module_id=$2 AND module_resource_id=$3",
        &[&OWNER, &MODULE, &child, &root_package],
    ).expect("restore synthetic parent");
    sql.execute(
        "INSERT INTO yichen_resource.external_index_quarantine_v2 \
         VALUES ($1,$2,$3,'synthetic.corrupt',1,1,1)",
        &[&OWNER, &MODULE, &child],
    ).expect("existing isolation marker");
    assert_eq!(rebuild(revision), Err(Error::SourcesInvalid));
    assert!(sql.query_opt(
        "SELECT 1 FROM yichen_resource.external_index_quarantine_v2 WHERE owner_id=$1 AND module_id=$2",
        &[&OWNER, &MODULE],
    ).expect("read quarantine").is_some());
    sql.execute("DELETE FROM yichen_resource.external_index_quarantine_v2 WHERE owner_id=$1 AND module_id=$2", &[&OWNER, &MODULE])
        .expect("remove synthetic marker after proving no production change");

    sql.execute(
        "INSERT INTO yichen_resource.external_index_module_state_v2 \
         (owner_id,module_id,module_order,status,sync_revision,updated_at_unix_ms) \
         VALUES ('empty-owner',$1,1,'error',1,1)",
        &[&MODULE],
    ).expect("synthetic empty error partition");
    assert_eq!(store.external_index_v2_rebuild_failed_module("empty-owner", MODULE, 1, || Ok(())), Err(Error::SourcesMissing));

    // Change a projected payload without changing its keys/count. Verification
    // must fail even after complete insertion and roll back every batch.
    sql.batch_execute(
        "CREATE FUNCTION yichen_resource.rebuild_fixture_alter_projection() RETURNS trigger LANGUAGE plpgsql AS $$ \
           BEGIN IF NEW.remote_id='rebuild-204' THEN NEW.mechanical_name='wrong'; END IF; RETURN NEW; END; $$; \
         CREATE TRIGGER rebuild_fixture_alter_projection BEFORE INSERT ON yichen_resource.external_index_aggregate_v2 \
           FOR EACH ROW EXECUTE FUNCTION yichen_resource.rebuild_fixture_alter_projection();",
    ).expect("projection fault injection");
    assert_eq!(rebuild(revision), Err(Error::VerificationFailed));
    assert!(snapshot(&mut sql, AGGREGATE, false).is_empty());
    assert_eq!(observe(), Ok(revision));
    sql.batch_execute("DROP TRIGGER rebuild_fixture_alter_projection ON yichen_resource.external_index_aggregate_v2")
        .expect("disable synthetic fault");

    let another_store = PostgresExternalCollectionStore::new(catalog.connect(&target).expect("second writer"));
    let barrier = Barrier::new(2);
    let results = std::thread::scope(|scope| {
        let first = scope.spawn(|| { barrier.wait(); rebuild(revision) });
        barrier.wait();
        let second = another_store.external_index_v2_rebuild_failed_module(OWNER, MODULE, revision, || Ok(()));
        [first.join().expect("first writer"), second]
    });
    let succeeded = results.iter().find_map(|result| result.as_ref().ok()).expect("one rebuild commits");
    assert_eq!(succeeded.entry_count, 206);
    assert_eq!(succeeded.status, "healthy");
    assert_eq!(results.iter().filter(|result| **result == Err(Error::StateChanged)).count(), 1);
    assert_eq!(observe(), Err(Error::StateChanged));
    assert!(snapshot(&mut sql, SOURCES, false) == originals, "source values must not change");
    assert!(snapshot(&mut sql, AGGREGATE, true) == unrelated, "other module/owner must not change");
    let projection = sql.query(
        "SELECT (to_jsonb(a) - 'content_fingerprint')::text FROM yichen_resource.external_index_aggregate_v2 a \
         WHERE owner_id=$1 AND module_id=$2 ORDER BY module_resource_id",
        &[&OWNER, &MODULE],
    ).expect("read stored projection").iter().map(|row| row.get::<_, String>(0)).collect::<Vec<_>>();
    assert!(projection == originals, "the persisted projection must match every source");
    drop(another_store);
    drop(store);
    drop(sql);
    manager.stop(StopReason::ApplicationShutdown).expect("cold-stop isolated PG");
    manager.start().expect("cold-start isolated PG");
    let cold = PostgresExternalCollectionStore::new(manager.database_catalog().expect("cold catalog")
        .connect(&target).expect("cold store"));
    let view = cold.external_index_v2_list_view(OWNER, &ExternalIndexV2ListRequest {
        module_id: None, remote_provider: None, parent_module_resource_id: None,
        after_module_resource_id: None, query: None, include_total: Some(true), limit: 10,
    }).expect("cold aggregate page");
    assert_eq!(view.total_count, Some(205));
    assert!(view.module_status.iter().any(|status| status.module_id == MODULE && status.status == "healthy" && status.entry_count == 206));
    drop(cold);
    manager.stop(StopReason::ApplicationShutdown).expect("stop isolated PG");
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn external_collection_keeps_stable_ids_and_rejects_remote_snapshot_mutation() {
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime environment variable"),
    )
    .canonicalize()
    .expect("runtime");
    let root = std::env::temp_dir().join(format!(
        "yichen-external-collection-real-{}-{}",
        std::process::id(),
        TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).expect("root");
    let root = root.canonicalize().expect("canonical root");
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("e".repeat(64)).expect("credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("cluster");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start");
    let key = WorkspaceDatabaseKey::new("f".repeat(32)).expect("key");
    let target = DatabaseTarget::workspace(&key);
    let catalog = manager.database_catalog().expect("catalog");
    catalog.ensure_workspace_database(&key).expect("database");
    catalog
        .apply_migrations(
            &target,
            &external_collection_migration_set().expect("external migration"),
        )
        .expect("apply external migration");
    let store = PostgresExternalCollectionStore::new(catalog.connect(&target).expect("connect"));

    let first = store
        .collect_link(&ExternalCollectLinkRequest {
            owner_id: "owner-a".to_owned(),
            raw_url: "https://github.com/Fenglin-Maple/star-owner".to_owned(),
            display_name: "Star Owner".to_owned(),
            account_ref: None,
            now_unix_ms: 1_000,
        })
        .expect("collect generic web");
    assert!(first.created);
    assert_eq!(first.entry.external_resource_id, 1);

    let duplicate = store
        .collect_link(&ExternalCollectLinkRequest {
            display_name: "Must not overwrite the user name".to_owned(),
            now_unix_ms: 1_001,
            ..ExternalCollectLinkRequest {
                owner_id: "owner-a".to_owned(),
                raw_url: "https://github.com/Fenglin-Maple/star-owner".to_owned(),
                display_name: String::new(),
                account_ref: None,
                now_unix_ms: 0,
            }
        })
        .expect("collect duplicate");
    assert!(!duplicate.created);
    assert_eq!(
        duplicate.entry.external_resource_id,
        first.entry.external_resource_id
    );
    assert_eq!(duplicate.entry.user_display_name, "Star Owner");

    let renamed = store
        .rename_entry(
            "owner-a",
            first.entry.external_resource_id,
            first.entry.row_revision,
            "Pinned project",
            1_002,
        )
        .expect("rename");
    assert_eq!(
        renamed.external_resource_id,
        first.entry.external_resource_id
    );
    store
        .delete_entry(
            "owner-a",
            renamed.external_resource_id,
            renamed.row_revision,
        )
        .expect("delete");
    let reimported = store
        .collect_link(&ExternalCollectLinkRequest {
            owner_id: "owner-a".to_owned(),
            raw_url: "https://github.com/Fenglin-Maple/star-owner".to_owned(),
            display_name: "Reimported project".to_owned(),
            account_ref: None,
            now_unix_ms: 1_003,
        })
        .expect("reimport");
    assert!(reimported.entry.external_resource_id > renamed.external_resource_id);

    let collection = store
        .create_or_get_entry(&bilibili_entry("favorite", "9001", "Favorites", 2_000))
        .expect("collection")
        .entry;
    assert_eq!(collection.entry_role, ExternalEntryRole::Collection);

    let snapshot_error = store
        .apply_collection_snapshot(&ExternalCollectionSnapshotRequest {
            owner_id: "owner-a".to_owned(),
            collection_external_resource_id: collection.external_resource_id,
            expected_collection_revision: collection.row_revision,
            members: Vec::new(),
            snapshot_kind: ExternalCollectionSnapshotKind::Complete,
            now_unix_ms: 2_001,
        })
        .expect_err("remote collection membership is immutable after indexing");
    assert_eq!(
        snapshot_error.kind(),
        ExternalCollectionErrorKind::ImmutableRemotePayload
    );
    let members = store
        .list_collection_members("owner-a", collection.external_resource_id)
        .expect("list after rejected snapshot");
    assert!(members.is_empty());

    let settings = store
        .save_module_settings(&SaveExternalModuleSettingsRequest {
            owner_id: "owner-a".to_owned(),
            module_id: BILIBILI_MODULE_ID.to_owned(),
            enabled: false,
            settings_version: 1,
            settings: json!({"preferred_quality": "1080p"}),
            account_ref: Some("protected-account-ref".to_owned()),
            expected_revision: None,
            now_unix_ms: 3_000,
        })
        .expect("save settings");
    assert_settings(&settings);
    assert!(
        !store
            .module_enabled("owner-a", BILIBILI_MODULE_ID)
            .expect("enabled")
    );

    let mut verification = catalog.connect(&target).expect("verification connection");
    let local_identity_table: Option<String> = verification
        .query_one(
            "SELECT to_regclass('yichen_resource.identities')::text",
            &[],
        )
        .expect("local table probe")
        .get(0);
    assert_eq!(local_identity_table, None);
    drop(verification);

    manager.stop(StopReason::ApplicationShutdown).expect("stop");
    fs::remove_dir_all(root).expect("cleanup");
}

fn bilibili_entry(
    resource_kind: &str,
    remote_id: &str,
    display_name: &str,
    now_unix_ms: u64,
) -> ExternalCollectEntryRequest {
    ExternalCollectEntryRequest {
        owner_id: "owner-a".to_owned(),
        module_id: BILIBILI_MODULE_ID.to_owned(),
        module_resource_kind: resource_kind.to_owned(),
        remote_id: remote_id.to_owned(),
        canonical_url: Some(match resource_kind {
            "video" => format!("https://www.bilibili.com/video/{remote_id}"),
            "article" => format!("https://www.bilibili.com/read/{remote_id}"),
            "favorite" => {
                format!("https://space.bilibili.com/1/favlist?fid={remote_id}")
            }
            _ => panic!("unsupported fixture kind"),
        }),
        initial_display_name: display_name.to_owned(),
        account_ref: Some("protected-account-ref".to_owned()),
        remote_status: ExternalRemoteStatus::Active,
        source_fields_version: 1,
        source_fields: json!({}),
        mark_refreshed: true,
        now_unix_ms,
    }
}

fn assert_settings(settings: &ExternalModuleSettingsRecord) {
    assert_eq!(settings.owner_id, "owner-a");
    assert_eq!(settings.module_id, BILIBILI_MODULE_ID);
    assert!(!settings.enabled);
    assert_eq!(
        settings.account_ref.as_deref(),
        Some("protected-account-ref")
    );
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn external_index_v2_sync_isolates_corrupt_module_and_repairs() {
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime environment variable"),
    )
    .canonicalize()
    .expect("runtime");
    let root = std::env::temp_dir().join(format!(
        "yichen-external-v2-isolation-{}-{}",
        std::process::id(),
        TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).expect("root");
    let root = root.canonicalize().expect("canonical root");
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("e".repeat(64)).expect("credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("cluster");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start");
    let key = WorkspaceDatabaseKey::new("d".repeat(32)).expect("key");
    let target = DatabaseTarget::workspace(&key);
    let catalog = manager.database_catalog().expect("catalog");
    catalog.ensure_workspace_database(&key).expect("database");
    catalog
        .apply_migrations(
            &target,
            &external_collection_migration_set().expect("external migration"),
        )
        .expect("apply external migration");
    let store = PostgresExternalCollectionStore::new(catalog.connect(&target).expect("connect"));
    let owner = "owner-v2";

    let import = |module_id: &str, remote_id: &str| {
        store
            .external_index_v2_import(
                owner,
                &ExternalIndexV2ImportRequest {
                    module_id: module_id.to_owned(),
                    candidates: vec![ExternalIndexV2ImportCandidate {
                        resource_kind: "video".to_owned(),
                        remote_provider: None,
                        remote_id: remote_id.to_owned(),
                        canonical_url: None,
                        mechanical_name: format!("title-{remote_id}"),
                        source_fields: json!({}),
                        usage_pipeline: ExternalIndexV2UsagePipeline::Video,
                        remote_status: "active".to_owned(),
                    }],
                },
            )
            .expect("import")
    };
    import(BILIBILI_MODULE_ID, "BV1a");
    import(MODULE_WEB_PAGE, "https://example.com/a");
    store
        .external_index_v2_sync_module(owner, BILIBILI_MODULE_ID, 1_000)
        .expect("sync bilibili");
    store
        .external_index_v2_sync_module(owner, MODULE_WEB_PAGE, 1_001)
        .expect("sync web");

    let list_all = |after: Option<u64>| {
        store
            .external_index_v2_list_view(
                owner,
                &ExternalIndexV2ListRequest {
                    module_id: None,
                    remote_provider: None,
                    parent_module_resource_id: None,
                    after_module_resource_id: after,
                    query: None,
                    include_total: Some(true),
                    limit: 200,
                },
            )
            .expect("list all")
    };
    let view = list_all(None);
    assert_eq!(view.entries.len(), 2);
    assert!(view.module_status.iter().all(|s| s.status == "healthy"));
    assert_ne!(
        view.entries[0].module_resource_id, view.entries[1].module_resource_id,
        "owner-wide ids must stay unique across modules",
    );

    let first_page = store
        .external_index_v2_list_view(
            owner,
            &ExternalIndexV2ListRequest {
                module_id: None,
                remote_provider: None,
                parent_module_resource_id: None,
                after_module_resource_id: None,
                query: None,
                include_total: Some(true),
                limit: 1,
            },
        )
        .expect("first keyset page");
    assert_eq!(first_page.entries.len(), 1);
    assert_eq!(first_page.total_count, Some(2));
    assert!(first_page.has_more);
    assert!(!first_page.module_status.is_empty());
    let second_page = store
        .external_index_v2_list_view(
            owner,
            &ExternalIndexV2ListRequest {
                module_id: None,
                remote_provider: None,
                parent_module_resource_id: None,
                after_module_resource_id: first_page.next_after_module_resource_id,
                query: None,
                include_total: Some(false),
                limit: 1,
            },
        )
        .expect("second keyset page");
    assert_eq!(second_page.entries.len(), 1);
    assert_ne!(
        first_page.entries[0].module_resource_id,
        second_page.entries[0].module_resource_id,
    );
    assert_eq!(second_page.total_count, None);
    assert!(second_page.module_status.is_empty());

    // Simulate a partition-level data change: remove the bilibili package.
    // Only that module's aggregate rows disappear; web_page keeps serving.
    let bilibili_package = view
        .entries
        .iter()
        .find(|entry| entry.module_id == BILIBILI_MODULE_ID)
        .expect("bilibili package");
    store
        .external_index_v2_delete(
            owner,
            &yichen_contracts::ExternalIndexV2DeleteRequest {
                module_id: BILIBILI_MODULE_ID.to_owned(),
                module_resource_id: bilibili_package.module_resource_id,
                expected_remote_id: bilibili_package.remote_id.clone(),
                expected_created_at_unix_ms: bilibili_package.created_at_unix_ms,
                expected_row_revision: bilibili_package.row_revision,
            },
        )
        .expect("delete bilibili package");
    let view = list_all(None);
    assert!(
        view.entries
            .iter()
            .all(|entry| entry.module_id == MODULE_WEB_PAGE),
        "deleted module rows must disappear from the aggregate"
    );
    let bilibili_status = view
        .module_status
        .iter()
        .find(|status| status.module_id == BILIBILI_MODULE_ID)
        .expect("bilibili status");
    assert_eq!(bilibili_status.status, "healthy");
    assert_eq!(bilibili_status.entry_count, 0);
    let web_status = view
        .module_status
        .iter()
        .find(|status| status.module_id == MODULE_WEB_PAGE)
        .expect("web status");
    assert_eq!(web_status.status, "healthy");

    let states = store
        .external_index_v2_module_states(owner)
        .expect("module states");
    assert!(
        states
            .iter()
            .any(|s| { s.module_id == BILIBILI_MODULE_ID && s.status == "healthy" })
    );

    // A new import into web_page must still work while bilibili has no rows.
    import(MODULE_WEB_PAGE, "https://example.com/b");
    let view = list_all(None);
    assert_eq!(view.entries.len(), 2);
    assert!(
        view.entries
            .iter()
            .all(|entry| entry.module_id == MODULE_WEB_PAGE)
    );

    // Re-import bilibili; the aggregate picks the new row back up.
    import(BILIBILI_MODULE_ID, "BV1a");
    store
        .external_index_v2_sync_module(owner, BILIBILI_MODULE_ID, 2_000)
        .expect("sync re-imported bilibili");
    let view = list_all(None);
    assert_eq!(view.entries.len(), 3);
    assert!(
        view.entries
            .iter()
            .any(|entry| entry.module_id == BILIBILI_MODULE_ID)
    );

    let searchable = store
        .external_index_v2_import(
            owner,
            &ExternalIndexV2ImportRequest {
                module_id: BILIBILI_MODULE_ID.to_owned(),
                candidates: vec![ExternalIndexV2ImportCandidate {
                    resource_kind: "video".to_owned(),
                    remote_provider: Some("bilibili".to_owned()),
                    remote_id: "BVCHUNRI42".to_owned(),
                    canonical_url: Some("https://www.bilibili.com/video/BVCHUNRI42".to_owned()),
                    mechanical_name: "春日测试曲目".to_owned(),
                    source_fields: json!({"title": "春日测试曲目"}),
                    usage_pipeline: ExternalIndexV2UsagePipeline::Video,
                    remote_status: "active".to_owned(),
                }],
            },
        )
        .expect("import searchable row")
        .created
        .remove(0);
    for (query, provider) in [
        ("测试曲", Some("bilibili")),
        ("BVCHUNRI", None),
        ("bilibili.com/video/BVCHUN", None),
    ] {
        let result = store
            .external_index_v2_list_view(
                owner,
                &ExternalIndexV2ListRequest {
                    module_id: Some(BILIBILI_MODULE_ID.to_owned()),
                    remote_provider: provider.map(str::to_owned),
                    parent_module_resource_id: None,
                    after_module_resource_id: None,
                    query: Some(query.to_owned()),
                    include_total: Some(true),
                    limit: 20,
                },
            )
            .expect("indexed substring search");
        assert_eq!(result.total_count, Some(1), "query={query}");
        assert_eq!(result.entries, vec![searchable.clone()], "query={query}");
    }

    drop(store);
    let _ = manager.stop(StopReason::ApplicationShutdown);
    fs::remove_dir_all(root).expect("cleanup");
}
