use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use yichen_contracts::{
    ExternalIndexV2ImportCandidate, ExternalIndexV2ImportRequest, ExternalIndexV2MergeRequest,
    ExternalIndexV2Role, ExternalIndexV2UpdateEntryRequest, ExternalIndexV2UsagePipeline,
    ExternalIndexV2UserContent, LlmToolboxOperation, LlmToolboxRoute, LlmToolboxSubmission,
    LlmToolboxSubmitRequest, RESOURCE_INDEX_EXECUTION_TARGET_ID, ResourceIndexExecutionBinding,
    ResourceIndexExecutionSnapshot, ResourceIndexModelBindingIntent,
    ResourceManagerIndexActivityLoadRequest, ResourceManagerIndexBatch,
    ResourceManagerIndexControlAction, ResourceManagerIndexControlRequest,
    ResourceManagerIndexControlState, ResourceManagerIndexRun, ResourceManagerIndexRunStatus,
    ResourceManagerIndexStatus, ResourceManagerResourceInfo, ResourceManagerScanScope,
};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, MigrationSet, PostgresClusterInitializer,
    PostgresProcessManager, WorkspaceDatabaseKey,
};
use yichen_resource::external_collection::{
    ExternalCollectionErrorKind, PostgresExternalCollectionStore,
    external_collection_migration_set, v2_content_fingerprint,
};
use yichen_resource::{
    PostgresResourceIdentityStore, ResourceIdentityErrorKind, ResourceIdentityState,
    ResourceLogicPackageMoveDisposition, ResourceManagerRecoverableIndexRunOrigin,
    StageIndexBatchRequest, resource_migration_set,
};
use yichen_runtime::StopReason;

static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime; isolated ledger only"]
fn stage3_cancel_recovery_preserves_published_target_and_cancels_unpublished_siblings() {
    use yichen_resource::stage3::{Stage3KnowledgeCancelEvidence, Stage3KnowledgeControlGate};

    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").unwrap())
        .canonicalize().unwrap();
    let root = std::env::temp_dir().join(format!("yichen-stage3-cancel-{}-{}",
        std::process::id(), TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)));
    fs::create_dir(&root).expect("fresh fixture root");
    let cluster = root.canonicalize().unwrap().join("cluster");
    let credential = BootstrapCredential::from_secret("p".repeat(64)).unwrap();
    PostgresClusterInitializer::new(&runtime, &cluster).unwrap().initialize(&credential).unwrap();
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).unwrap();
    manager.start().unwrap();
    let catalog = manager.database_catalog().unwrap();
    let key = WorkspaceDatabaseKey::new("c".repeat(32)).unwrap();
    let target = DatabaseTarget::workspace(&key);
    catalog.ensure_workspace_database(&key).unwrap();
    catalog.apply_migrations(&target, &resource_migration_set().unwrap()).unwrap();
    let mut inspect = catalog.connect(&target).unwrap();
    inspect.batch_execute(
        "INSERT INTO yichen_resource.stage3_knowledge_batches
            (owner_id,workspace_id,batch_id,command_id,request_sha256,result_payload,reindex,
             channel_id,model_id,definition_fingerprint,status,control_state,control_revision,created_at_unix_ms,updated_at_unix_ms)
         VALUES ('owner','workspace','batch','command',repeat('a',64),'{}',false,
                 'channel','model',repeat('b',64),'running','active',1,1,1);
         INSERT INTO yichen_resource.stage3_knowledge_package_tasks
            (owner_id,workspace_id,batch_id,task_id,package_ordinal,package_key,selection_payload,source_fence_sha256,
             generation,state,worker_id,runtime_session_id,lease_token,lease_expires_at_unix_ms,
             total_target_count,completed_target_count,failed_target_count,cancelled_target_count,created_at_unix_ms,updated_at_unix_ms)
         VALUES ('owner','workspace','batch','task',0,'local:entry',
                 '{\"source_kind\":\"local\",\"entry_id\":\"entry\",\"selected_item_ids\":null}',repeat('c',64),
                 1,'running','old-worker','old-runtime','old-lease',10,3,0,0,0,1,1);
         INSERT INTO yichen_resource.stage3_knowledge_targets
            (owner_id,task_id,target_ordinal,source_key,source_revision,identity_payload,file_name,
             classification_id,indexed_at_unix_ms,state,attempt_count,created_at_unix_ms,updated_at_unix_ms)
         VALUES
            ('owner','task',0,'source-0','rev','{\"source_kind\":\"local\",\"item_id\":\"item-0\"}',
             'untouched.txt','classification',1,'queued',0,1,1),
            ('owner','task',1,'source-1','rev','{\"source_kind\":\"local\",\"item_id\":\"item-1\"}',
             'published.txt','classification',1,'running',2,1,1),
            ('owner','task',2,'source-2','rev','{\"source_kind\":\"local\",\"item_id\":\"item-2\"}',
             'attempted.txt','classification',1,'queued',1,1,1);",
    ).unwrap();
    let store = PostgresResourceIdentityStore::new_with_heartbeat(
        catalog.connect(&target).unwrap(), catalog.connect(&target).unwrap(),
    );
    let cancellation = store.apply_stage3_knowledge_control("owner", &ResourceManagerIndexControlRequest {
        batch_id: "batch".into(), expected_control_revision: 1, action: ResourceManagerIndexControlAction::Cancel,
    }, 11).unwrap();
    assert_eq!(cancellation.control.state, ResourceManagerIndexControlState::CancelRequested);
    let recovered = store.claim_stage3_knowledge_task("owner", "workspace", "worker", "new-runtime", "lease-1", 12)
        .unwrap().expect("recover possibly published claim");
    assert_eq!((recovered.target.target_ordinal, recovered.target.attempt_count), (1, 2));
    assert_eq!(store.stage3_knowledge_control_gate("owner", &recovered, 12).unwrap(), Stage3KnowledgeControlGate::Cancel);
    // The runtime supplies this evidence only after reading the exact formal ingest.
    let source = "d".repeat(64);
    store.cancel_stage3_knowledge_claim("owner", &recovered, Stage3KnowledgeCancelEvidence::Published {
        source_sha256: &source, cleaned_copy_ref: "copies/fixture.md", knowledge_version: 7,
    }, 13).unwrap();
    let remaining = store.claim_stage3_knowledge_task("owner", "workspace", "worker", "new-runtime", "lease-2", 14)
        .unwrap().expect("reconcile the other attempted target");
    assert_eq!((remaining.target.target_ordinal, remaining.target.attempt_count), (2, 1));
    store.cancel_stage3_knowledge_claim("owner", &remaining, Stage3KnowledgeCancelEvidence::Unpublished, 15).unwrap();
    assert_eq!(store.stage3_knowledge_batch_progress("owner", "batch").unwrap().control.state,
        ResourceManagerIndexControlState::Cancelled);
    let rows = inspect.query("SELECT state,attempt_count,knowledge_version FROM yichen_resource.stage3_knowledge_targets ORDER BY target_ordinal", &[]).unwrap();
    let states = rows.iter().map(|row| (row.get::<_, &str>(0), row.get::<_, i32>(1), row.get::<_, Option<i64>>(2))).collect::<Vec<_>>();
    assert_eq!(states, vec![("cancelled",0,None),("completed",2,Some(7)),("cancelled",1,None)]);
    drop(inspect);
    drop(store);
    manager.stop(StopReason::ApplicationShutdown).unwrap();
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn external_reimport_replaces_exact_url_without_breaking_package_identity() {
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime environment variable"),
    )
    .canonicalize()
    .expect("runtime");
    let root = std::env::temp_dir().join(format!(
        "yichen-external-reimport-real-{}-{}",
        std::process::id(),
        TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).expect("root");
    let root = root.canonicalize().expect("canonical root");
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("r".repeat(64)).expect("credential");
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
    let external_migrations = external_collection_migration_set().expect("external migrations");
    let released_prefix = MigrationSet::new(
        external_migrations.module().clone(),
        external_migrations.migrations()[..8].to_vec(),
    )
    .expect("released external migration prefix");
    catalog
        .apply_migrations(&target, &released_prefix)
        .expect("apply external migrations through v8");
    let mut seed = catalog.connect(&target).expect("legacy seed connection");
    seed.batch_execute(
        "INSERT INTO yichen_resource.external_index_entries_v2
         (owner_id,module_id,module_resource_id,role,module_resource_kind,remote_provider,
          remote_id,canonical_url,user_display_name,mechanical_name,source_fields_json,
          user_content_json,usage_pipeline,parent_module_id,parent_module_resource_id,
          remote_status,row_revision,created_at_unix_ms,updated_at_unix_ms)
         VALUES
          ('duplicate-owner','netmusic_music',7001,'package','song','netease',
           'legacy-a','https://music.example/duplicate',NULL,'旧重复 A','{}','{}',
           'external.audio',NULL,NULL,'active',1,1,1),
          ('duplicate-owner','netmusic_music',7002,'package','song','netease',
           'legacy-b','https://music.example/duplicate',NULL,'旧重复 B','{}','{}',
           'external.audio',NULL,NULL,'active',1,1,1);",
    )
    .expect("seed legacy duplicate URLs");
    drop(seed);
    catalog
        .apply_migrations(&target, &external_migrations)
        .expect("v9 must retain and accept legacy duplicate URLs");
    catalog
        .apply_migrations(
            &target,
            &resource_migration_set().expect("resource migrations"),
        )
        .expect("apply resource migrations for logic locations");
    let store = PostgresExternalCollectionStore::new(
        catalog.connect(&target).expect("external connection"),
    );
    let identities =
        PostgresResourceIdentityStore::new(catalog.connect(&target).expect("identity connection"));

    let candidate =
        |remote_id: &str, url: &str, name: &str, marker: &str| ExternalIndexV2ImportCandidate {
            resource_kind: "song".to_owned(),
            remote_provider: Some("netease".to_owned()),
            remote_id: remote_id.to_owned(),
            canonical_url: Some(url.to_owned()),
            mechanical_name: name.to_owned(),
            source_fields: serde_json::json!({"name": name, "marker": marker}),
            usage_pipeline: ExternalIndexV2UsagePipeline::Audio,
            remote_status: "active".to_owned(),
        };
    let ambiguous = store
        .external_index_v2_import(
            "duplicate-owner",
            &ExternalIndexV2ImportRequest {
                module_id: "netmusic_music".to_owned(),
                candidates: vec![candidate(
                    "legacy-c",
                    "https://music.example/duplicate",
                    "不能猜测覆写目标",
                    "ambiguous",
                )],
            },
        )
        .expect("ambiguous URL is a business result");
    assert!(ambiguous.created.is_empty());
    assert!(ambiguous.existing.is_empty());
    assert_eq!(ambiguous.skipped.len(), 1);
    assert!(ambiguous.skipped[0].reason.contains("多个既有资源"));
    let mut missing_url = candidate(
        "missing-url",
        "https://unused.invalid",
        "缺少网址",
        "missing",
    );
    missing_url.canonical_url = None;
    let missing_url = store
        .external_index_v2_import(
            "reimport-owner",
            &ExternalIndexV2ImportRequest {
                module_id: "netmusic_music".to_owned(),
                candidates: vec![missing_url],
            },
        )
        .expect("missing URL is a skipped business result");
    assert!(missing_url.created.is_empty());
    assert_eq!(missing_url.skipped.len(), 1);
    assert_eq!(missing_url.skipped[0].reason, "empty canonical url");
    let first = store
        .external_index_v2_import(
            "reimport-owner",
            &ExternalIndexV2ImportRequest {
                module_id: "netmusic_music".to_owned(),
                candidates: vec![candidate(
                    "remote-old",
                    "https://music.example/song/1?from=raw#part",
                    "旧名称",
                    "old-only",
                )],
            },
        )
        .expect("initial import")
        .created
        .remove(0);
    let sibling = store
        .external_index_v2_import(
            "reimport-owner",
            &ExternalIndexV2ImportRequest {
                module_id: "netmusic_music".to_owned(),
                candidates: vec![candidate(
                    "remote-sibling",
                    "https://music.example/song/2",
                    "同包资源",
                    "sibling",
                )],
            },
        )
        .expect("sibling import")
        .created
        .remove(0);
    let merged = store
        .external_index_v2_merge(
            "reimport-owner",
            &ExternalIndexV2MergeRequest {
                module_id: "netmusic_music".to_owned(),
                package_ids: vec![first.module_resource_id, sibling.module_resource_id],
                new_name: "保留的资源包".to_owned(),
            },
        )
        .expect("merge package");
    let parent_id = merged
        .entries
        .iter()
        .find(|entry| entry.role == ExternalIndexV2Role::Package)
        .expect("parent package")
        .module_resource_id;
    let before_edit = store
        .external_index_v2_get("reimport-owner", "netmusic_music", first.module_resource_id)
        .expect("read item")
        .expect("item");
    let edited = store
        .external_index_v2_update(
            "reimport-owner",
            &ExternalIndexV2UpdateEntryRequest {
                module_id: "netmusic_music".to_owned(),
                module_resource_id: first.module_resource_id,
                expected_row_revision: before_edit.row_revision,
                user_display_name: Some("人工名称".to_owned()),
                user_content: Some(ExternalIndexV2UserContent {
                    author: Some("人工作者".to_owned()),
                    description: Some("人工简介".to_owned()),
                    comments: Some("人工评论".to_owned()),
                }),
            },
        )
        .expect("manual edit")
        .entry;
    let replacement = store
        .external_index_v2_import(
            "reimport-owner",
            &ExternalIndexV2ImportRequest {
                module_id: "netmusic_music".to_owned(),
                candidates: vec![candidate(
                    "remote-new",
                    "https://music.example/song/1?from=raw#part",
                    "渠道新名称",
                    "new-only",
                )],
            },
        )
        .expect("exact-url reimport");
    assert!(replacement.created.is_empty());
    assert!(replacement.skipped.is_empty());
    let replaced = replacement.existing.first().expect("updated entry");
    assert_eq!(replaced.module_resource_id, first.module_resource_id);
    assert_eq!(replaced.role, ExternalIndexV2Role::Item);
    assert_eq!(replaced.parent_module_resource_id, Some(parent_id));
    assert_eq!(replaced.remote_id, "remote-new");
    assert_eq!(replaced.mechanical_name, "渠道新名称");
    assert_eq!(
        replaced.source_fields,
        serde_json::json!({
            "name": "渠道新名称",
            "marker": "new-only",
        })
    );
    assert_eq!(replaced.user_display_name, None);
    assert_eq!(replaced.user_content, ExternalIndexV2UserContent::default());
    assert!(replaced.row_revision > edited.row_revision);
    assert_ne!(
        v2_content_fingerprint(replaced),
        v2_content_fingerprint(&edited),
        "provider ids are source data and must participate in stale-id detection",
    );

    let stale = store
        .external_index_v2_update(
            "reimport-owner",
            &ExternalIndexV2UpdateEntryRequest {
                module_id: "netmusic_music".to_owned(),
                module_resource_id: first.module_resource_id,
                expected_row_revision: edited.row_revision,
                user_display_name: Some("过期编辑".to_owned()),
                user_content: None,
            },
        )
        .expect_err("reimport must invalidate stale manual edits");
    assert_eq!(stale.kind(), ExternalCollectionErrorKind::RevisionConflict);

    let different_url = store
        .external_index_v2_import(
            "reimport-owner",
            &ExternalIndexV2ImportRequest {
                module_id: "netmusic_music".to_owned(),
                candidates: vec![candidate(
                    "remote-new",
                    "https://music.example/song/1?from=other#part",
                    "不同原始网址",
                    "different-url",
                )],
            },
        )
        .expect("same remote id with different URL is new");
    assert_eq!(different_url.created.len(), 1);
    assert!(different_url.existing.is_empty());

    let web_url = "https://example.com/article?raw=1#section";
    let web_candidate =
        |provider: &str, remote_id: &str, title: &str| ExternalIndexV2ImportCandidate {
            resource_kind: "web_page".to_owned(),
            remote_provider: Some(provider.to_owned()),
            remote_id: remote_id.to_owned(),
            canonical_url: Some(web_url.to_owned()),
            mechanical_name: title.to_owned(),
            source_fields: serde_json::json!({"title": title, "provider": provider}),
            usage_pipeline: ExternalIndexV2UsagePipeline::Web,
            remote_status: "active".to_owned(),
        };
    let located = store
        .external_index_v2_import(
            "reimport-owner",
            &ExternalIndexV2ImportRequest {
                module_id: "web_page".to_owned(),
                candidates: vec![web_candidate("chrome", "capture-old", "旧网页")],
            },
        )
        .expect("initial browser import")
        .created
        .remove(0);
    let folder = identities
        .create_resource_logic_folder("reimport-owner", None, "网页收藏")
        .expect("logic folder");
    let old_location_fingerprint = v2_content_fingerprint(&located);
    identities
        .set_resource_logic_external_package_location(
            "reimport-owner",
            located.module_resource_id,
            Some(folder.folder_id),
            Some("web_page"),
            Some(&old_location_fingerprint),
            100,
        )
        .expect("initial logic location");
    let located_reimport = store
        .external_index_v2_import(
            "reimport-owner",
            &ExternalIndexV2ImportRequest {
                module_id: "web_page".to_owned(),
                candidates: vec![web_candidate("edge", "capture-new", "新网页")],
            },
        )
        .expect("same URL may update provider source data")
        .existing
        .remove(0);
    assert_eq!(
        located_reimport.module_resource_id,
        located.module_resource_id
    );
    assert_eq!(located_reimport.remote_provider.as_deref(), Some("edge"));
    assert_eq!(located_reimport.remote_id, "capture-new");
    let new_location_fingerprint = v2_content_fingerprint(&located_reimport);
    assert_ne!(new_location_fingerprint, old_location_fingerprint);
    let location = identities
        .load_resource_logic_external_package_locations("reimport-owner")
        .expect("locations after reimport")
        .into_iter()
        .find(|location| {
            location.module_id.as_deref() == Some("web_page")
                && location.external_resource_id == located.module_resource_id
        })
        .expect("preserved logic location");
    assert_eq!(location.folder_id, Some(folder.folder_id));
    assert_eq!(
        location.content_fingerprint.as_deref(),
        Some(new_location_fingerprint.as_str())
    );
    let stale_move = identities
        .set_resource_logic_external_package_location_if_source_matches(
            "reimport-owner",
            located.module_resource_id,
            None,
            "web_page",
            &located.resource_kind,
            located.remote_provider.as_deref(),
            &located.remote_id,
            located.canonical_url.as_deref(),
            &old_location_fingerprint,
            101,
        )
        .expect_err("a move based on the pre-import source must not write a stale fingerprint");
    assert_eq!(
        stale_move.kind(),
        ResourceIdentityErrorKind::RevisionConflict
    );

    manager.stop(StopReason::ApplicationShutdown).expect("stop");
    drop(manager);
    fs::remove_dir_all(&root).expect("remove test root");
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn stage2_source_authority_migration_removes_the_legacy_receipt_fk() {
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime environment variable"),
    )
    .canonicalize()
    .expect("runtime");
    let root = std::env::temp_dir().join(format!(
        "yichen-stage2-source-authority-real-{}-{}",
        std::process::id(),
        TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).expect("root");
    let root = root.canonicalize().expect("canonical root");
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("m".repeat(64)).expect("credential");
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

    let migrations = resource_migration_set().expect("resource migrations");
    let released_prefix = MigrationSet::new(
        migrations.module().clone(),
        migrations.migrations()[..47].to_vec(),
    )
    .expect("released migration prefix");
    catalog
        .apply_migrations(&target, &released_prefix)
        .expect("apply through v47");
    let legacy_count = catalog
        .connect(&target)
        .expect("connect before v48")
        .query_one(
            "SELECT count(*) AS count
             FROM pg_constraint
             WHERE contype = 'f'
               AND conrelid = 'yichen_resource.resource_stage2_sessions'::regclass
               AND confrelid = 'yichen_resource.resource_index_publication_pairs'::regclass",
            &[],
        )
        .expect("inspect legacy FK")
        .get::<_, i64>("count");
    assert_eq!(legacy_count, 1);

    catalog
        .apply_migrations(&target, &migrations)
        .expect("apply v48");
    let current_count = catalog
        .connect(&target)
        .expect("connect after v48")
        .query_one(
            "SELECT count(*) AS count
             FROM pg_constraint
             WHERE contype = 'f'
               AND conrelid = 'yichen_resource.resource_stage2_sessions'::regclass
               AND confrelid = 'yichen_resource.resource_index_publication_pairs'::regclass",
            &[],
        )
        .expect("inspect current FK set")
        .get::<_, i64>("count");
    assert_eq!(current_count, 0);

    manager.stop(StopReason::ApplicationShutdown).expect("stop");
    drop(manager);
    fs::remove_dir_all(&root).expect("remove test root");
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn resource_logic_organizer_is_owner_scoped_single_parented_and_fail_closed() {
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime environment variable"),
    )
    .canonicalize()
    .expect("runtime");
    let root = std::env::temp_dir().join(format!(
        "yichen-resource-logic-real-{}-{}",
        std::process::id(),
        TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).expect("root");
    let root = root.canonicalize().expect("canonical root");
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("l".repeat(64)).expect("credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("cluster");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start");
    let key = WorkspaceDatabaseKey::new("e".repeat(32)).expect("key");
    let target = DatabaseTarget::workspace(&key);
    let catalog = manager.database_catalog().expect("catalog");
    catalog.ensure_workspace_database(&key).expect("database");
    catalog
        .apply_migrations(&target, &resource_migration_set().expect("migration"))
        .expect("apply migration");
    let store = PostgresResourceIdentityStore::new(catalog.connect(&target).expect("connect"));

    let owner_a = "logic-owner-a";
    let owner_b = "logic-owner-b";
    let root_a = store
        .create_resource_logic_folder(owner_a, None, " 收藏 ")
        .expect("owner A root");
    assert_eq!(root_a.name, "收藏");
    let root_b = store
        .create_resource_logic_folder(owner_b, None, "收藏")
        .expect("same name for owner B");
    assert_eq!(
        store
            .create_resource_logic_folder(owner_a, None, "收藏")
            .expect_err("same-owner sibling duplicate")
            .kind(),
        ResourceIdentityErrorKind::RevisionConflict
    );
    let child_a = store
        .create_resource_logic_folder(owner_a, Some(root_a.folder_id), "子目录")
        .expect("child");
    assert_eq!(
        store
            .move_resource_logic_folder(owner_a, root_a.folder_id, Some(child_a.folder_id))
            .expect_err("cycle")
            .kind(),
        ResourceIdentityErrorKind::RevisionConflict
    );

    store
        .set_resource_logic_package_location(owner_a, 101, Some(root_a.folder_id))
        .expect("initial package location");
    store
        .set_resource_logic_package_location(owner_a, 101, Some(child_a.folder_id))
        .expect("move same package");
    store
        .set_resource_logic_package_location(owner_b, 101, Some(root_b.folder_id))
        .expect("same resource ID remains owner scoped");
    assert_eq!(
        store
            .load_resource_logic_package_locations(owner_a)
            .expect("owner A locations"),
        vec![yichen_resource::ResourceLogicPackageLocationRecord {
            resource_id: 101,
            folder_id: child_a.folder_id,
        }]
    );

    let preview = store
        .delete_resource_logic_folder(owner_a, root_a.folder_id, false, None, None)
        .expect("non-empty preview");
    assert!(!preview.deleted);
    assert_eq!(preview.descendant_folder_count, 1);
    assert_eq!(preview.package_location_count, 1);
    store
        .create_resource_logic_folder(owner_a, Some(child_a.folder_id), "确认后新增")
        .expect("concurrent logical change before confirmation");
    let refreshed_preview = store
        .delete_resource_logic_folder(
            owner_a,
            root_a.folder_id,
            true,
            Some(preview.descendant_folder_count),
            Some(preview.package_location_count),
        )
        .expect("stale confirmation refreshes preview");
    assert!(!refreshed_preview.deleted);
    assert_eq!(refreshed_preview.descendant_folder_count, 2);
    let deleted = store
        .delete_resource_logic_folder(
            owner_a,
            root_a.folder_id,
            true,
            Some(refreshed_preview.descendant_folder_count),
            Some(refreshed_preview.package_location_count),
        )
        .expect("confirmed delete");
    assert!(deleted.deleted);
    assert!(
        store
            .load_resource_logic_folders(owner_a)
            .expect("owner A folders")
            .is_empty()
    );
    assert!(
        store
            .load_resource_logic_package_locations(owner_a)
            .expect("owner A locations after cascade")
            .is_empty()
    );
    assert_eq!(
        store
            .load_resource_logic_folders(owner_b)
            .expect("owner B folders"),
        vec![root_b.clone()]
    );

    let external_root = store
        .create_resource_logic_folder(owner_a, None, "External only")
        .expect("external-only folder");
    let fingerprint = "a".repeat(64);
    for (owner, folder, module) in [
        (owner_a, external_root.folder_id, "netmusic"),
        (owner_b, root_b.folder_id, "netmusic"),
    ] {
        store
            .set_resource_logic_external_package_location(
                owner,
                301,
                Some(folder),
                Some(module),
                Some(&fingerprint),
                100,
            )
            .expect("external location");
    }
    let preview = store
        .delete_resource_logic_folder(owner_a, external_root.folder_id, false, None, None)
        .expect("external-only preview");
    assert!(!preview.deleted);
    assert_eq!(preview.descendant_folder_count, 0);
    assert_eq!(preview.package_location_count, 1);
    // Same numeric ID in another module is a separate location, including in descendants.
    let external_child = store
        .create_resource_logic_folder(owner_a, Some(external_root.folder_id), "Child")
        .expect("external child");
    store
        .set_resource_logic_external_package_location(
            owner_a,
            301,
            Some(external_child.folder_id),
            Some("bilibili"),
            Some(&fingerprint),
            101,
        )
        .expect("second module location");
    store
        .set_resource_logic_package_location(owner_a, 301, Some(external_child.folder_id))
        .expect("mixed local location");
    let refreshed = store
        .delete_resource_logic_folder(
            owner_a,
            external_root.folder_id,
            true,
            Some(preview.descendant_folder_count),
            Some(preview.package_location_count),
        )
        .expect("stale confirmation must not delete");
    assert!(!refreshed.deleted);
    assert_eq!(refreshed.descendant_folder_count, 1);
    assert_eq!(refreshed.package_location_count, 3);
    let deleted = store
        .delete_resource_logic_folder(
            owner_a,
            external_root.folder_id,
            true,
            Some(refreshed.descendant_folder_count),
            Some(refreshed.package_location_count),
        )
        .expect("mixed external/local confirmed deletion");
    assert!(deleted.deleted);
    let detached = store
        .load_resource_logic_external_package_locations(owner_a)
        .expect("external identity survives folder deletion");
    assert_eq!(detached.len(), 2);
    assert!(detached.iter().all(|location| {
        location.external_resource_id == 301
            && location.folder_id.is_none()
            && location.module_id.is_some()
            && location.content_fingerprint.as_deref() == Some(fingerprint.as_str())
    }));
    let other_owner = store
        .load_resource_logic_external_package_locations(owner_b)
        .expect("owner B external locations");
    assert_eq!(other_owner.len(), 1);
    assert_eq!(other_owner[0].folder_id, Some(root_b.folder_id));
    assert!(
        store
            .load_resource_logic_package_locations(owner_a)
            .expect("owner A package locations after external detach")
            .is_empty()
    );

    let prune_folder = store
        .create_resource_logic_folder(owner_a, None, "清理测试")
        .expect("prune folder");
    store
        .save_catalog(
            owner_a,
            0,
            &ResourceManagerScanScope {
                scan_scope_id: "resource-catalog".to_owned(),
                root_display_name: "Resources".to_owned(),
                activated_at_unix_ms: 100,
                generation: 1,
            },
            &[],
            100,
        )
        .expect("authoritative empty catalog");
    for resource_id in [201, 202] {
        store
            .set_resource_logic_package_location(owner_a, resource_id, Some(prune_folder.folder_id))
            .expect("seed prune location");
    }
    let (snapshot_catalog, snapshot_folders, snapshot_locations) = store
        .load_resource_logic_snapshot(owner_a)
        .expect("coherent logic snapshot")
        .expect("catalog exists");
    assert!(snapshot_catalog.resources.is_empty());
    assert_eq!(snapshot_folders, vec![prune_folder.clone()]);
    assert_eq!(snapshot_locations.len(), 2);
    let (catalog_snapshot, _, locations_after_read) = store
        .load_resource_logic_snapshot(owner_a)
        .expect("reading a partial projection is non-destructive")
        .expect("catalog exists");
    assert!(catalog_snapshot.resources.is_empty());
    assert_eq!(locations_after_read.len(), 2);
    assert_eq!(
        store
            .move_resource_logic_package_for_current_catalog(
                owner_a,
                201,
                Some(prune_folder.folder_id),
            )
            .expect("empty catalog rejects a stale package"),
        ResourceLogicPackageMoveDisposition::PackageUnavailable
    );

    let missing_owner = "logic-owner-without-catalog";
    let missing_folder = store
        .create_resource_logic_folder(missing_owner, None, "保留位置")
        .expect("missing-catalog folder");
    store
        .set_resource_logic_package_location(missing_owner, 301, Some(missing_folder.folder_id))
        .expect("missing-catalog location");
    assert!(
        store
            .load_resource_logic_snapshot(missing_owner)
            .expect("missing catalog remains distinct from empty catalog")
            .is_none()
    );
    assert_eq!(
        store
            .move_resource_logic_package_for_current_catalog(
                missing_owner,
                301,
                Some(missing_folder.folder_id),
            )
            .expect("missing catalog fails closed"),
        ResourceLogicPackageMoveDisposition::SourceUnavailable
    );
    assert!(
        store
            .load_resource_logic_snapshot(missing_owner)
            .expect("missing catalog is not an empty catalog")
            .is_none()
    );
    assert_eq!(
        store
            .load_resource_logic_package_locations(missing_owner)
            .expect("location survives missing catalog")
            .len(),
        1
    );

    drop(store);
    manager.stop(StopReason::ApplicationShutdown).expect("stop");
    drop(manager);
    fs::remove_dir_all(&root).expect("remove test root");
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn resource_storage_round_trips_identity_binding_and_activity() {
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime environment variable"),
    )
    .canonicalize()
    .expect("runtime");
    let root = std::env::temp_dir().join(format!(
        "yichen-resource-real-{}-{}",
        std::process::id(),
        TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).expect("root");
    let root = root.canonicalize().expect("canonical root");
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("r".repeat(64)).expect("credential");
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
        .apply_migrations(&target, &resource_migration_set().expect("migration"))
        .expect("apply migration");
    let store = PostgresResourceIdentityStore::new(catalog.connect(&target).expect("connect"));

    let binding_owner = "resource-execution-binding-owner";
    let default_binding = store
        .load_execution_binding(binding_owner, RESOURCE_INDEX_EXECUTION_TARGET_ID, 900)
        .expect("materialize default execution binding");
    assert_eq!(default_binding.revision, 1);
    assert_eq!(
        default_binding.intent,
        ResourceIndexModelBindingIntent::UseDefault
    );
    assert_eq!(
        store
            .load_execution_binding(binding_owner, RESOURCE_INDEX_EXECUTION_TARGET_ID, 901,)
            .expect("reload default execution binding"),
        default_binding
    );

    let explicit_intent = ResourceIndexModelBindingIntent::Explicit {
        channel_id: "channel-a".to_owned(),
        model_id: "model-a".to_owned(),
    };
    let saved_binding = store
        .save_execution_binding(
            binding_owner,
            RESOURCE_INDEX_EXECUTION_TARGET_ID,
            default_binding.revision,
            &explicit_intent,
            902,
        )
        .expect("save explicit execution binding");
    assert_eq!(saved_binding.revision, 2);
    assert_eq!(saved_binding.intent, explicit_intent);
    let reloaded_store =
        PostgresResourceIdentityStore::new(catalog.connect(&target).expect("reconnect"));
    assert_eq!(
        reloaded_store
            .load_execution_binding(binding_owner, RESOURCE_INDEX_EXECUTION_TARGET_ID, 903,)
            .expect("reload explicit execution binding"),
        saved_binding
    );
    drop(reloaded_store);

    let first = store.reserve(1_000).expect("reserve first");
    assert_eq!(first.resource_id, 1);
    let first = store
        .activate(first.resource_id, first.revision, 1_001)
        .expect("activate first");
    let first = store
        .delete(first.resource_id, first.revision, 1_002)
        .expect("delete first");
    assert_eq!(first.state, ResourceIdentityState::Deleted);

    let second = store.reserve(1_003).expect("reserve second");
    assert_eq!(second.resource_id, 2);
    let second = store
        .abandon(second.resource_id, second.revision, 1_004)
        .expect("abandon second");
    assert_eq!(second.state, ResourceIdentityState::Abandoned);
    assert_eq!(
        store
            .get(first.resource_id)
            .expect("get first")
            .expect("first record")
            .state,
        ResourceIdentityState::Deleted
    );

    let owner_id = "resource-activity-owner";
    let batch_id = "resource-activity-batch";
    let activity_route = yichen_contracts::LlmToolboxRoute {
        channel_id: "channel-a".to_owned(),
        model_id: "model-a".to_owned(),
        definition_fingerprint: "a".repeat(64),
    };
    let activity_execution_snapshot = ResourceIndexExecutionSnapshot::frozen(
        &ResourceIndexExecutionBinding {
            target_id: RESOURCE_INDEX_EXECUTION_TARGET_ID.to_owned(),
            intent: ResourceIndexModelBindingIntent::Explicit {
                channel_id: activity_route.channel_id.clone(),
                model_id: activity_route.model_id.clone(),
            },
            revision: 1,
            updated_at_unix_ms: 2_000,
        },
        "c".repeat(64),
        activity_route,
    );
    let pipeline_payload = serde_json::json!({
        "execution_mode": "automatic",
        "execution_snapshot": activity_execution_snapshot,
        "pipeline_snapshot": {
            "root_plan": {
                "pipeline_id": "builtin.software",
                "pipeline_version": 1,
                "plan_hash": "f".repeat(64)
            }
        }
    })
    .to_string();
    let mut seed = catalog.connect(&target).expect("seed connection");
    seed.execute(
        "INSERT INTO yichen_resource.index_batches
         (batch_id, owner_id, status, force, prompt, resource_count, payload,
          created_at_unix_ms, updated_at_unix_ms)
         VALUES ($1, $2, 1, FALSE, '', 2, ($3::text)::jsonb, 2000, 2000)",
        &[&batch_id, &owner_id, &pipeline_payload],
    )
    .expect("seed activity batch");
    for (run_id, entry_id, status) in [
        ("resource-activity-run-a", "entry-a", 1_i16),
        ("resource-activity-run-b", "entry-b", 2_i16),
    ] {
        seed.execute(
            "INSERT INTO yichen_resource.index_runs
             (run_id, batch_id, entry_id, expected_revision, status, error_code,
              payload, created_at_unix_ms, updated_at_unix_ms, attempt_count)
             VALUES ($1, $2, $3, 1, $4, NULL, '{}'::jsonb, 2000, 2000, 1)",
            &[&run_id, &batch_id, &entry_id, &status],
        )
        .expect("seed activity run");
    }
    seed.execute(
        "INSERT INTO yichen_resource.index_batch_controls
         (batch_id, state, revision, last_feedback_code, updated_at_unix_ms)
         VALUES ($1, 0, 1, NULL, 2000)",
        &[&batch_id],
    )
    .expect("seed activity control");
    for (run_id, stage_id, stage_label) in [
        ("resource-activity-run-a", "stage-running", "Running"),
        ("resource-activity-run-b", "stage-waiting", "Waiting"),
    ] {
        seed.execute(
            "INSERT INTO yichen_resource.index_run_progress
             (run_id, batch_id, current_stage_id, current_stage_label,
              total_steps, completed_steps, waiting_reason, last_feedback_code,
              exact_error_path, revision, updated_at_unix_ms)
             VALUES ($1, $2, $3, $4, 4, 1, NULL, NULL, NULL, 1, 2000)",
            &[&run_id, &batch_id, &stage_id, &stage_label],
        )
        .expect("seed activity progress");
    }
    drop(seed);

    let activity = store
        .load_index_activity(
            owner_id,
            &ResourceManagerIndexActivityLoadRequest {
                terminal_limit: 5,
                after_revision: None,
            },
            2_100,
        )
        .expect("load activity");
    assert_eq!(activity.activities.len(), 1);
    assert_eq!(activity.activities[0].batch.batch_id, batch_id);
    assert_eq!(activity.activities[0].batch.resource_count, 2);
    assert_eq!(activity.activities[0].run_progress.len(), 2);
    assert!(activity.has_active_work);
    let unchanged = store
        .load_index_activity(
            owner_id,
            &ResourceManagerIndexActivityLoadRequest {
                terminal_limit: 5,
                after_revision: Some(activity.snapshot_revision),
            },
            2_101,
        )
        .expect("load unchanged activity");
    assert!(unchanged.unchanged);
    assert!(unchanged.activities.is_empty());

    let staged_activity_payload = |work_len: usize, current_work_index: usize| {
        let work = (0..work_len)
            .map(|index| {
                serde_json::json!({
                    "ordinal": index + 1,
                    "kind": "classification_llm",
                    "step_id": format!("attempt-1-staged-work-{index}"),
                    "pipeline_id": "builtin.software",
                    "plan_hash": "f".repeat(64),
                    "node_id": format!("staged-node-{index}"),
                    "frozen_route": {
                        "binding": {
                            "kind": "explicit",
                            "channel_id": "channel-a",
                            "model_id": "model-a"
                        },
                        "route": {
                            "channel_id": "channel-a",
                            "model_id": "model-a",
                            "definition_fingerprint": "a".repeat(64)
                        }
                    }
                })
            })
            .collect::<Vec<_>>();
        serde_json::json!({
            "llm_invocation": {
                "phase": "accepted",
                "generation": 1,
                "previous_started_steps": 0,
                "request": {
                    "step_id": "attempt-1-staged-active",
                    "channel_id": "channel-a",
                    "model_id": "model-a",
                    "definition_fingerprint": "a".repeat(64)
                },
                "context": {
                    "schema_id": yichen_resource::RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_ID,
                    "schema_version":
                        yichen_resource::RESOURCE_INDEX_PIPELINE_CONTEXT_SCHEMA_VERSION,
                    "engine_version":
                        yichen_resource::RESOURCE_INDEX_PIPELINE_STAGED_ENGINE_VERSION,
                    "current_work_index": current_work_index,
                    "repair_attempt": 0,
                    "work": work
                }
            }
        })
        .to_string()
    };
    for (case, work_len, current_work_index, expected_node) in [
        (1_i32, 101_usize, 99_usize, Some("staged-node-99")),
        (2_i32, 101_usize, 100_usize, Some("staged-node-100")),
        (3_i32, 100_usize, 99_usize, Some("staged-node-99")),
        (4_i32, 100_usize, 100_usize, None),
    ] {
        let payload = staged_activity_payload(work_len, current_work_index);
        let mut probe = catalog.connect(&target).expect("activity index probe");
        probe
            .execute(
                "UPDATE yichen_resource.index_runs
                 SET payload = ($2::text)::jsonb, updated_at_unix_ms = 2100 + $3
                 WHERE run_id = $1",
                &[&"resource-activity-run-a", &payload, &case],
            )
            .expect("set staged activity checkpoint");
        probe
            .execute(
                "UPDATE yichen_resource.index_run_progress
                 SET current_stage_id = $3,
                     current_stage_label = 'Staged activity probe',
                     total_steps = $4, completed_steps = $5,
                     revision = revision + 1, updated_at_unix_ms = 2100 + $2
                 WHERE run_id = $1",
                &[
                    &"resource-activity-run-a",
                    &case,
                    &format!("staged-node-{current_work_index}"),
                    &i32::try_from(work_len).expect("work length"),
                    &i32::try_from(current_work_index).expect("work index"),
                ],
            )
            .expect("advance activity projection revision");
        drop(probe);
        let projected = store
            .load_index_activity(
                owner_id,
                &ResourceManagerIndexActivityLoadRequest {
                    terminal_limit: 5,
                    after_revision: None,
                },
                2_110 + u64::try_from(case).expect("case"),
            )
            .expect("project staged activity index");
        let activity = projected.activities.first().expect("activity batch");
        let checkpoint = activity
            .run_checkpoints
            .iter()
            .find(|checkpoint| checkpoint.run_id == "resource-activity-run-a");
        match expected_node {
            Some(expected_node) => {
                let checkpoint = checkpoint.expect("bounded work index must project");
                assert_eq!(checkpoint.node_id, expected_node);
                assert_eq!(
                    checkpoint.completed_steps,
                    u32::try_from(current_work_index).expect("work index")
                );
            }
            None => {
                assert!(checkpoint.is_none(), "out-of-range work must not project");
                let progress = activity
                    .run_progress
                    .iter()
                    .find(|progress| progress.run_id == "resource-activity-run-a")
                    .expect("run progress");
                assert_eq!(
                    progress.last_feedback_code.as_deref(),
                    Some(yichen_resource::RESOURCE_INDEX_PIPELINE_CHECKPOINT_INVALID_CODE)
                );
            }
        }
    }

    let yielded_payload = staged_activity_payload(1, 0);
    let mut yielded_probe = catalog.connect(&target).expect("yielded activity probe");
    yielded_probe
        .execute(
            "UPDATE yichen_resource.index_runs
             SET payload = ($2::text)::jsonb, updated_at_unix_ms = 2190
             WHERE run_id = $1",
            &[&"resource-activity-run-a", &yielded_payload],
        )
        .expect("retain accepted invocation receipt");
    yielded_probe
        .execute(
            "UPDATE yichen_resource.index_run_progress
             SET current_stage_id = 'staged-node-0',
                 current_stage_label = 'Staged activity probe',
                 total_steps = 1, completed_steps = 0,
                 waiting_reason = 'resource.index_execution_interrupted',
                 last_feedback_code = 'resource.index_execution_interrupted',
                 exact_error_path = NULL, revision = revision + 1,
                 updated_at_unix_ms = 2190
             WHERE run_id = $1",
            &[&"resource-activity-run-a"],
        )
        .expect("retain exact checkpoint stage while yielded");
    drop(yielded_probe);
    store
        .load_index_activity(
            owner_id,
            &ResourceManagerIndexActivityLoadRequest {
                terminal_limit: 5,
                after_revision: None,
            },
            2_191,
        )
        .expect("load intentionally yielded accepted checkpoint");

    let drifted_payload = staged_activity_payload(4, 3);
    let mut drift_probe = catalog.connect(&target).expect("control drift probe");
    drift_probe
        .execute(
            "UPDATE yichen_resource.index_runs
             SET payload = ($2::text)::jsonb, updated_at_unix_ms = 2191
             WHERE run_id = $1",
            &[&"resource-activity-run-a", &drifted_payload],
        )
        .expect("seed active checkpoint drift");
    drift_probe
        .execute(
            "UPDATE yichen_resource.index_run_progress
             SET current_stage_id = 'resource.index_running',
                 current_stage_label = 'Indexing',
                 total_steps = 1, completed_steps = 0,
                 revision = revision + 1, updated_at_unix_ms = 2191
             WHERE run_id = $1",
            &[&"resource-activity-run-a"],
        )
        .expect("seed stale materialized progress");
    drop(drift_probe);
    store
        .load_index_activity(
            owner_id,
            &ResourceManagerIndexActivityLoadRequest {
                terminal_limit: 5,
                after_revision: None,
            },
            2_191,
        )
        .expect_err("active cursor drift must remain visible as an integrity failure");

    let control = store
        .apply_index_batch_control(
            owner_id,
            &ResourceManagerIndexControlRequest {
                batch_id: batch_id.to_owned(),
                action: ResourceManagerIndexControlAction::Pause,
                expected_control_revision: 1,
            },
            2_192,
        )
        .expect("pause must not depend on the rich checkpoint projection");
    assert_eq!(
        control.control.state,
        ResourceManagerIndexControlState::PauseRequested
    );
    assert_eq!(
        control.progress.status,
        ResourceManagerIndexRunStatus::Running
    );
    let cancelled = store
        .apply_index_batch_control(
            owner_id,
            &ResourceManagerIndexControlRequest {
                batch_id: batch_id.to_owned(),
                action: ResourceManagerIndexControlAction::Cancel,
                expected_control_revision: control.control.revision,
            },
            2_193,
        )
        .expect("cancel paused activity batch");
    assert_eq!(
        cancelled.control.state,
        ResourceManagerIndexControlState::CancelRequested
    );
    assert_eq!(
        cancelled.progress.status,
        ResourceManagerIndexRunStatus::Running
    );
    let mut control_probe = catalog.connect(&target).expect("control result probe");
    let control_receipt = control_probe
        .query_one(
            "SELECT payload #>> '{llm_invocation,phase}' AS phase,
                    attempt_count
             FROM yichen_resource.index_runs WHERE run_id = $1",
            &[&"resource-activity-run-a"],
        )
        .expect("read accepted receipt after pause and cancel");
    assert_eq!(control_receipt.get::<_, String>("phase"), "accepted");
    assert_eq!(control_receipt.get::<_, i32>("attempt_count"), 1);
    drop(control_probe);

    let lifecycle_owner = "resource-yield-lifecycle-owner";
    let lifecycle_batch_id = "resource-yield-lifecycle-batch";
    let lifecycle_run_id = "resource-yield-lifecycle-run";
    let lifecycle_entry_id = "resource-yield-lifecycle-entry";
    let lifecycle_binding = store
        .load_execution_binding(lifecycle_owner, RESOURCE_INDEX_EXECUTION_TARGET_ID, 4_000)
        .expect("materialize lifecycle binding");
    let initial_scope = ResourceManagerScanScope {
        scan_scope_id: "resource-yield-lifecycle-scope".to_owned(),
        root_display_name: "Lifecycle resources".to_owned(),
        activated_at_unix_ms: 4_000,
        generation: 1,
    };
    let initial_resource: ResourceManagerResourceInfo = serde_json::from_value(serde_json::json!({
        "entry_id": lifecycle_entry_id,
        "resource_id": 41,
        "record_revision": 1,
        "package_name": "lifecycle",
        "absolute_folder_path": r"C:\resources\lifecycle",
        "credential_absolute_path": r"C:\resources\lifecycle\lifecycle.ycr",
        "credential_file_name": "lifecycle.ycr",
        "credential_revision": 1,
        "credential_updated_at_unix_ms": 4000,
        "credential_modified_at_unix_ms": 4000,
        "credential_size_bytes": 1,
        "status": ResourceManagerIndexStatus::Unindexed.code(),
        "total_size_bytes": 1,
        "is_latest": null,
        "category": null,
        "keywords": [],
        "item_count": 0,
        "item_summary": [],
        "script_facts": {
            "boundary_kind": "directory",
            "primary_entry_ref": ".",
            "folder_modified_at_unix_ms": 4000,
            "indexed_folder_modified_at_unix_ms": null,
            "total_size_bytes": 1,
            "observed_at_unix_ms": 4000,
            "extractor_id": "resource.test",
            "extractor_version": "1",
            "completeness": "complete"
        },
        "llm_semantics": {},
        "items": [],
        "indexed_at_unix_ms": null,
        "update_detected": null
    }))
    .expect("lifecycle resource");
    store
        .save_catalog(
            lifecycle_owner,
            0,
            &initial_scope,
            std::slice::from_ref(&initial_resource),
            4_000,
        )
        .expect("seed lifecycle catalog");
    let awaiting_snapshot =
        ResourceIndexExecutionSnapshot::awaiting_default(&lifecycle_binding, "d".repeat(64));
    let lifecycle_batch = ResourceManagerIndexBatch {
        batch_id: lifecycle_batch_id.to_owned(),
        prompt: "Index lifecycle resource".to_owned(),
        engine_selector: yichen_contracts::ResourceIndexBatchEngineSelector::Legacy,
        stage1_direct_prompt_catalog: None,
        execution_mode: yichen_contracts::ResourceIndexStageExecutionMode::LegacyMonolith,
        stage_workflow: None,
        fact_review_rerun: None,
        stage1_direct_target_plan: None,
        fact_reindex_entries: Vec::new(),
        scheme_revision: 1,
        default_max_output_tokens: yichen_contracts::RESOURCE_INDEX_DEFAULT_MAX_OUTPUT_TOKENS,
        custom_fields: Vec::new(),
        prompt_catalog: None,
        pipeline_snapshot: None,
        execution_snapshot: awaiting_snapshot.clone(),
        resolved_llm_route: None,
        force: false,
        stage1_structure_only: false,
        status: ResourceManagerIndexRunStatus::WaitingForChannel,
        resource_count: 1,
        created_at_unix_ms: 4_010,
        updated_at_unix_ms: 4_010,
    };
    let lifecycle_run = ResourceManagerIndexRun {
        run_id: lifecycle_run_id.to_owned(),
        batch_id: lifecycle_batch_id.to_owned(),
        entry_id: lifecycle_entry_id.to_owned(),
        expected_revision: 1,
        status: ResourceManagerIndexRunStatus::WaitingForChannel,
        error_code: None,
        llm_invocation: None,
        stage1_direct_target_plan: None,
        created_at_unix_ms: 4_010,
        updated_at_unix_ms: 4_010,
    };
    let mut staged_resource = initial_resource.clone();
    staged_resource.record_revision = 2;
    staged_resource.status = ResourceManagerIndexStatus::WaitingForChannel;
    let staged_scope = ResourceManagerScanScope {
        generation: 2,
        ..initial_scope.clone()
    };
    store
        .stage_index_batch(StageIndexBatchRequest {
            owner_id: lifecycle_owner,
            runtime_session_id: "resource-lifecycle-session",
            expected_generation: 1,
            next_scope: &staged_scope,
            resources: std::slice::from_ref(&staged_resource),
            batch: &lifecycle_batch,
            runs: std::slice::from_ref(&lifecycle_run),
            expected_binding: &lifecycle_binding,
            now_unix_ms: 4_010,
        })
        .expect("stage lifecycle batch");
    let paused_head = store
        .apply_index_batch_control(
            lifecycle_owner,
            &ResourceManagerIndexControlRequest {
                batch_id: lifecycle_batch_id.to_owned(),
                action: ResourceManagerIndexControlAction::Pause,
                expected_control_revision: 1,
            },
            4_011,
        )
        .expect("pause unclaimed lifecycle head");
    assert_eq!(
        paused_head.control.state,
        ResourceManagerIndexControlState::Paused
    );
    let mut duplicate_batch = lifecycle_batch.clone();
    duplicate_batch.batch_id = "resource-yield-lifecycle-duplicate".to_owned();
    duplicate_batch.created_at_unix_ms = 4_012;
    duplicate_batch.updated_at_unix_ms = 4_012;
    let mut duplicate_run = lifecycle_run.clone();
    duplicate_run.run_id = "resource-yield-lifecycle-duplicate-run".to_owned();
    duplicate_run.batch_id = duplicate_batch.batch_id.clone();
    duplicate_run.expected_revision = 2;
    duplicate_run.created_at_unix_ms = 4_012;
    duplicate_run.updated_at_unix_ms = 4_012;
    let mut duplicate_resource = staged_resource.clone();
    duplicate_resource.record_revision = 3;
    let duplicate_scope = ResourceManagerScanScope {
        generation: 3,
        ..staged_scope.clone()
    };
    assert_eq!(
        store
            .stage_index_batch(StageIndexBatchRequest {
                owner_id: lifecycle_owner,
                runtime_session_id: "resource-lifecycle-session",
                expected_generation: 2,
                next_scope: &duplicate_scope,
                resources: std::slice::from_ref(&duplicate_resource),
                batch: &duplicate_batch,
                runs: std::slice::from_ref(&duplicate_run),
                expected_binding: &lifecycle_binding,
                now_unix_ms: 4_012,
            })
            .expect_err("a paused Stage 1 parent must retain the admission head")
            .kind(),
        ResourceIdentityErrorKind::BatchConflict
    );
    let after_rejected_duplicate = store
        .load_catalog(lifecycle_owner)
        .expect("load catalog after rejected duplicate")
        .expect("lifecycle catalog remains present");
    assert_eq!(after_rejected_duplicate.scope.generation, 2);
    assert_eq!(after_rejected_duplicate.resources[0].record_revision, 2);
    store
        .apply_index_batch_control(
            lifecycle_owner,
            &ResourceManagerIndexControlRequest {
                batch_id: lifecycle_batch_id.to_owned(),
                action: ResourceManagerIndexControlAction::Resume,
                expected_control_revision: paused_head.control.revision,
            },
            4_013,
        )
        .expect("resume the sole lifecycle head");
    let lifecycle_route = LlmToolboxRoute {
        channel_id: "channel-lifecycle".to_owned(),
        model_id: "model-lifecycle".to_owned(),
        definition_fingerprint: "e".repeat(64),
    };
    let frozen_snapshot = ResourceIndexExecutionSnapshot::frozen(
        &lifecycle_binding,
        "d".repeat(64),
        lifecycle_route.clone(),
    );
    store
        .record_ready_index_batch_execution_snapshot(
            lifecycle_owner,
            "resource-lifecycle-session",
            lifecycle_batch_id,
            &awaiting_snapshot,
            &frozen_snapshot,
            4_020,
        )
        .expect("freeze lifecycle route");
    let claim = store
        .claim_next_index_run_in_batch(
            lifecycle_owner,
            "resource-lifecycle-session",
            "resource-yield-worker-a",
            lifecycle_batch_id,
            4_030,
            4_130,
        )
        .expect("claim lifecycle run")
        .expect("lifecycle claim");
    let request = LlmToolboxSubmitRequest {
        job_id: lifecycle_run_id.to_owned(),
        step_id: "attempt-1-lifecycle".to_owned(),
        channel_id: Some(lifecycle_route.channel_id.clone()),
        model_id: Some(lifecycle_route.model_id.clone()),
        definition_fingerprint: Some(lifecycle_route.definition_fingerprint.clone()),
        operation: LlmToolboxOperation::Chat,
        required_capabilities: Vec::new(),
        input: serde_json::json!({"messages": [{"role": "user", "content": "index"}]}),
        parameters: serde_json::json!({}),
    };
    let prepared = store
        .prepare_index_run_llm_invocation(&claim, &request, 0, 4_040, &serde_json::json!({}), 4_040)
        .expect("prepare lifecycle invocation");
    let submitting = store
        .mark_index_run_llm_submitting(&prepared, 4_041)
        .expect("mark lifecycle submitting");
    let accepted = store
        .mark_index_run_llm_accepted(
            &submitting,
            &LlmToolboxSubmission {
                job_id: lifecycle_run_id.to_owned(),
                step_id: request.step_id.clone(),
                llm_task_id: "llm-task-lifecycle".to_owned(),
                resolved_route: lifecycle_route.clone(),
            },
            4_042,
        )
        .expect("mark lifecycle accepted");
    let accepted_invocation = accepted
        .run
        .llm_invocation
        .clone()
        .expect("accepted invocation");
    store
        .resume_index_run_current_invocation(
            &accepted,
            "resource.index_model_still_processing",
            4_060,
            4_050,
        )
        .expect("yield accepted lifecycle invocation");
    store
        .load_index_activity(
            lifecycle_owner,
            &ResourceManagerIndexActivityLoadRequest {
                terminal_limit: 1,
                after_revision: None,
            },
            4_051,
        )
        .expect("activity remains readable after intentional yield");
    let mut legacy_probe = catalog.connect(&target).expect("legacy yield probe");
    legacy_probe
        .execute(
            "UPDATE yichen_resource.index_run_progress
             SET current_stage_id = 'resource.index_waiting_for_channel',
                 current_stage_label = 'Waiting for channel',
                 revision = revision + 1, updated_at_unix_ms = 4052
             WHERE run_id = $1",
            &[&lifecycle_run_id],
        )
        .expect("seed historical yielded progress");
    legacy_probe
        .execute(
            "UPDATE yichen_resource.index_runs
             SET last_feedback_code = 'resource.index_execution_interrupted'
             WHERE run_id = $1",
            &[&lifecycle_run_id],
        )
        .expect("seed stale interrupted run feedback");
    drop(legacy_probe);
    let recovered = store
        .recoverable_index_run(
            lifecycle_owner,
            "resource-lifecycle-session",
            "resource-yield-worker-b",
            4_061,
            4_161,
        )
        .expect("recover yielded lifecycle run")
        .expect("yielded lifecycle recovery");
    assert_eq!(
        recovered.origin,
        ResourceManagerRecoverableIndexRunOrigin::IntentionalYield
    );
    assert_eq!(
        recovered.claim.run.llm_invocation,
        Some(accepted_invocation)
    );
    assert_eq!(
        recovered.claim.resource.index_execution.attempt_count,
        accepted.resource.index_execution.attempt_count
    );
    assert_eq!(recovered.claim.source, accepted.source);
    assert_eq!(
        recovered.claim.batch.execution_snapshot,
        accepted.batch.execution_snapshot
    );
    let recovered_activity = store
        .load_index_activity(
            lifecycle_owner,
            &ResourceManagerIndexActivityLoadRequest {
                terminal_limit: 1,
                after_revision: None,
            },
            4_062,
        )
        .expect("load normalized yielded activity");
    let recovered_progress = recovered_activity.activities[0]
        .run_progress
        .iter()
        .find(|progress| progress.run_id == lifecycle_run_id)
        .expect("recovered progress");
    assert_eq!(
        recovered_progress.current_stage_id,
        "resource.index_running"
    );
    assert_eq!(
        recovered_progress.last_feedback_code.as_deref(),
        Some("resource.index_invocation_resuming"),
        "a reclaimed intentional yield must not project stale interruption feedback"
    );
    let pause_requested = store
        .apply_index_batch_control(
            lifecycle_owner,
            &ResourceManagerIndexControlRequest {
                batch_id: lifecycle_batch_id.to_owned(),
                action: ResourceManagerIndexControlAction::Pause,
                expected_control_revision: 1,
            },
            4_063,
        )
        .expect("request lifecycle pause");
    assert_eq!(
        pause_requested.control.state,
        ResourceManagerIndexControlState::PauseRequested
    );
    let paused = store
        .checkpoint_index_batch_control(&recovered.claim, 4_064)
        .expect("pause discards unfinished invocation");
    assert_eq!(paused.state, ResourceManagerIndexControlState::Paused);
    let mut paused_probe = catalog.connect(&target).expect("paused run probe");
    let paused_row = paused_probe
        .query_one(
            "SELECT payload->>'llm_invocation' AS invocation,
                    attempt_count, claim_source_snapshot::text AS claim_source_snapshot, worker_id
             FROM yichen_resource.index_runs WHERE run_id = $1",
            &[&lifecycle_run_id],
        )
        .expect("read paused run");
    assert!(
        paused_row.get::<_, Option<String>>("invocation").is_none(),
        "pause must not preserve the cancelled provider invocation or checkpoint context"
    );
    assert_eq!(
        paused_row.get::<_, i32>("attempt_count"),
        0,
        "fresh resume must reuse, not consume, the interrupted attempt number"
    );
    assert!(
        paused_row
            .get::<_, Option<String>>("claim_source_snapshot")
            .is_none()
    );
    assert!(paused_row.get::<_, Option<String>>("worker_id").is_none());
    drop(paused_probe);

    let resumed = store
        .apply_index_batch_control(
            lifecycle_owner,
            &ResourceManagerIndexControlRequest {
                batch_id: lifecycle_batch_id.to_owned(),
                action: ResourceManagerIndexControlAction::Resume,
                expected_control_revision: paused.revision,
            },
            4_065,
        )
        .expect("resume lifecycle batch from its stable pause boundary");
    assert_eq!(
        resumed.control.state,
        ResourceManagerIndexControlState::Active
    );
    let resumed_claim = store
        .claim_next_index_run_in_batch(
            lifecycle_owner,
            "resource-lifecycle-session",
            "resource-yield-worker-c",
            lifecycle_batch_id,
            4_066,
            4_166,
        )
        .expect("claim resumed lifecycle run")
        .expect("resumed lifecycle claim");
    assert_eq!(resumed_claim.run.run_id, lifecycle_run_id);
    let pause_again = store
        .apply_index_batch_control(
            lifecycle_owner,
            &ResourceManagerIndexControlRequest {
                batch_id: lifecycle_batch_id.to_owned(),
                action: ResourceManagerIndexControlAction::Pause,
                expected_control_revision: resumed.control.revision,
            },
            4_067,
        )
        .expect("request second lifecycle pause");
    assert_eq!(
        pause_again.control.state,
        ResourceManagerIndexControlState::PauseRequested
    );
    let paused_again = store
        .checkpoint_index_batch_control(&resumed_claim, 4_068)
        .expect("checkpoint second lifecycle pause");
    let cancelled = store
        .apply_index_batch_control(
            lifecycle_owner,
            &ResourceManagerIndexControlRequest {
                batch_id: lifecycle_batch_id.to_owned(),
                action: ResourceManagerIndexControlAction::Cancel,
                expected_control_revision: paused_again.revision,
            },
            4_069,
        )
        .expect("cancel lifecycle batch from its stable pause boundary");
    assert_eq!(
        cancelled.control.state,
        ResourceManagerIndexControlState::Cancelled
    );

    let scheduler_owner = "resource-scheduler-owner";
    let scheduler_batch_id = "resource-scheduler-batch";
    let scheduler_snapshot = ResourceIndexExecutionSnapshot::awaiting_default(
        &ResourceIndexExecutionBinding::default_for_target(
            RESOURCE_INDEX_EXECUTION_TARGET_ID,
            3_000,
        ),
        "a".repeat(64),
    );
    let scheduler_batch = ResourceManagerIndexBatch {
        batch_id: scheduler_batch_id.to_owned(),
        prompt: "Index selected resources".to_owned(),
        engine_selector: yichen_contracts::ResourceIndexBatchEngineSelector::Legacy,
        stage1_direct_prompt_catalog: None,
        execution_mode: yichen_contracts::ResourceIndexStageExecutionMode::LegacyMonolith,
        stage_workflow: None,
        fact_review_rerun: None,
        stage1_direct_target_plan: None,
        fact_reindex_entries: Vec::new(),
        scheme_revision: 1,
        default_max_output_tokens: yichen_contracts::RESOURCE_INDEX_DEFAULT_MAX_OUTPUT_TOKENS,
        custom_fields: Vec::new(),
        prompt_catalog: None,
        pipeline_snapshot: None,
        execution_snapshot: scheduler_snapshot.clone(),
        resolved_llm_route: None,
        force: true,
        stage1_structure_only: false,
        status: ResourceManagerIndexRunStatus::WaitingForChannel,
        resource_count: 2,
        created_at_unix_ms: 3_000,
        updated_at_unix_ms: 3_000,
    };
    scheduler_batch.validate().expect("scheduler batch");
    let fresh_run = ResourceManagerIndexRun {
        run_id: "resource-scheduler-run-fresh".to_owned(),
        batch_id: scheduler_batch_id.to_owned(),
        entry_id: "entry-fresh".to_owned(),
        expected_revision: 1,
        status: ResourceManagerIndexRunStatus::WaitingForChannel,
        error_code: None,
        llm_invocation: None,
        stage1_direct_target_plan: None,
        created_at_unix_ms: 3_000,
        updated_at_unix_ms: 3_000,
    };
    fresh_run.validate().expect("fresh scheduler run");
    let scheduler_batch_payload =
        serde_json::to_string(&scheduler_batch).expect("scheduler batch payload");
    let fresh_run_payload = serde_json::to_string(&fresh_run).expect("fresh run payload");
    let failed_run_payload = serde_json::json!({
        "llm_invocation": {
            "phase": "accepted"
        }
    })
    .to_string();
    let mut seed = catalog.connect(&target).expect("scheduler seed");
    seed.execute(
        "INSERT INTO yichen_resource.index_batches
         (batch_id, owner_id, runtime_session_id, status, force, prompt,
          resource_count, payload, created_at_unix_ms, updated_at_unix_ms)
         VALUES ($1, $2, 'resource-scheduler-session', 2, TRUE, $3, 2,
                 ($4::text)::jsonb, 3000, 3000)",
        &[
            &scheduler_batch_id,
            &scheduler_owner,
            &scheduler_batch.prompt,
            &scheduler_batch_payload,
        ],
    )
    .expect("seed scheduler batch");
    seed.execute(
        "INSERT INTO yichen_resource.index_runs
         (run_id, batch_id, entry_id, expected_revision, status, error_code,
          payload, created_at_unix_ms, updated_at_unix_ms, attempt_count,
          last_feedback_code)
         VALUES
         ('resource-scheduler-run-failed', $1, 'entry-failed', 1, 4,
          'resource.index_pipeline_field_output_invalid', ($2::text)::jsonb,
          3000, 3000, 1, 'resource.index_pipeline_field_output_invalid'),
         ($3, $1, $4, 1, 2, NULL, ($5::text)::jsonb, 3000, 3000, 0, NULL)",
        &[
            &scheduler_batch_id,
            &failed_run_payload,
            &fresh_run.run_id,
            &fresh_run.entry_id,
            &fresh_run_payload,
        ],
    )
    .expect("seed scheduler runs");
    seed.execute(
        "INSERT INTO yichen_resource.index_batch_controls
         (batch_id, state, revision, last_feedback_code, updated_at_unix_ms)
         VALUES ($1, 0, 1, NULL, 3000)",
        &[&scheduler_batch_id],
    )
    .expect("seed scheduler control");
    seed.execute(
        "INSERT INTO yichen_resource.index_run_progress
         (run_id, batch_id, current_stage_id, current_stage_label,
          total_steps, completed_steps, waiting_reason, last_feedback_code,
          exact_error_path, revision, updated_at_unix_ms)
         VALUES ($1, $2, 'resource.index_waiting_for_channel',
                 'Waiting for channel', 1, 0, NULL, NULL, NULL, 1, 3000)",
        &[&fresh_run.run_id, &scheduler_batch_id],
    )
    .expect("seed scheduler progress");
    drop(seed);

    assert!(
        store
            .next_resumable_index_batch(scheduler_owner, "resource-scheduler-session", 3_100,)
            .expect("look for resumable scheduler work")
            .is_none()
    );
    assert_eq!(
        store
            .next_ready_index_batch(scheduler_owner, "resource-scheduler-session", 3_100)
            .expect("failed receipt must not hide fresh work")
            .expect("fresh scheduler batch")
            .batch_id,
        scheduler_batch_id
    );
    store
        .defer_ready_index_batch_route(
            scheduler_owner,
            "resource-scheduler-session",
            scheduler_batch_id,
            &scheduler_snapshot,
            "resource.index_route_temporarily_unavailable",
            3_300,
            3_200,
        )
        .expect("defer only fresh waiting work");
    let mut inspect = catalog.connect(&target).expect("inspect scheduler rows");
    let row = inspect
        .query_one(
            "SELECT next_retry_at_unix_ms, last_feedback_code
             FROM yichen_resource.index_runs WHERE run_id = $1",
            &[&fresh_run.run_id],
        )
        .expect("fresh scheduler row");
    assert_eq!(
        row.get::<_, Option<i64>>("next_retry_at_unix_ms"),
        Some(3_300)
    );
    assert_eq!(
        row.get::<_, Option<String>>("last_feedback_code")
            .as_deref(),
        Some("resource.index_route_temporarily_unavailable")
    );
    drop(inspect);

    let mut benchmark_seed = catalog.connect(&target).expect("benchmark seed");
    for entry_count in [1_i32, 10, 100] {
        let benchmark_owner = format!("resource-activity-benchmark-{entry_count}");
        for index in 0..entry_count {
            let batch_id = format!("resource-benchmark-{entry_count}-batch-{index:03}");
            let run_id = format!("resource-benchmark-{entry_count}-run-{index:03}");
            let entry_id = format!("resource-benchmark-{entry_count}-entry-{index:03}");
            let updated_at = 10_000_i64 + i64::from(index);
            benchmark_seed
                .execute(
                    "INSERT INTO yichen_resource.index_batches
                     (batch_id, owner_id, status, force, prompt, resource_count, payload,
                      created_at_unix_ms, updated_at_unix_ms)
                     VALUES ($1, $2, 1, FALSE, '', 1, '{}'::jsonb, $3, $3)",
                    &[&batch_id, &benchmark_owner, &updated_at],
                )
                .expect("benchmark batch");
            benchmark_seed
                .execute(
                    "INSERT INTO yichen_resource.index_runs
                     (run_id, batch_id, entry_id, expected_revision, status, error_code,
                      payload, created_at_unix_ms, updated_at_unix_ms, attempt_count)
                     VALUES ($1, $2, $3, 1, 1, NULL, '{}'::jsonb, $4, $4, 1)",
                    &[&run_id, &batch_id, &entry_id, &updated_at],
                )
                .expect("benchmark run");
            benchmark_seed
                .execute(
                    "INSERT INTO yichen_resource.index_batch_controls
                     (batch_id, state, revision, last_feedback_code, updated_at_unix_ms)
                     VALUES ($1, 0, 1, NULL, $2)",
                    &[&batch_id, &updated_at],
                )
                .expect("benchmark control");
            benchmark_seed
                .execute(
                    "INSERT INTO yichen_resource.index_run_progress
                     (run_id, batch_id, current_stage_id, current_stage_label,
                      total_steps, completed_steps, waiting_reason, last_feedback_code,
                      exact_error_path, revision, updated_at_unix_ms)
                     VALUES ($1, $2, 'resource.index_running', 'Running', 1, 0,
                             NULL, NULL, NULL, 1, $3)",
                    &[&run_id, &batch_id, &updated_at],
                )
                .expect("benchmark progress");
        }
    }
    drop(benchmark_seed);
    for entry_count in [1_u32, 10, 100] {
        let benchmark_owner = format!("resource-activity-benchmark-{entry_count}");
        let request = ResourceManagerIndexActivityLoadRequest {
            terminal_limit: 1,
            after_revision: None,
        };
        store
            .load_index_activity(&benchmark_owner, &request, 20_000)
            .expect("warm activity query");
        let mut samples_us = Vec::new();
        for sample in 0..7_u64 {
            let started = Instant::now();
            let result = store
                .load_index_activity(&benchmark_owner, &request, 20_001 + sample)
                .expect("timed activity query");
            samples_us.push(started.elapsed().as_micros());
            assert_eq!(result.activities.len(), entry_count as usize);
        }
        samples_us.sort_unstable();
        let median_us = samples_us[samples_us.len() / 2];
        let p95_index = ((samples_us.len() * 95).div_ceil(100)).saturating_sub(1);
        let p95_us = samples_us[p95_index];
        println!(
            "resource_activity_query entries={entry_count} median_us={median_us} p95_us={p95_us}"
        );
    }

    drop(store);
    manager.stop(StopReason::ApplicationShutdown).expect("stop");
    fs::remove_dir_all(root).expect("cleanup");
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn stage3_poison_head_is_atomically_quarantined_before_the_next_claim() {
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime environment variable"),
    )
    .canonicalize()
    .expect("runtime");
    let root = std::env::temp_dir().join(format!(
        "yichen-stage3-poison-real-{}-{}",
        std::process::id(),
        TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).expect("root");
    let root = root.canonicalize().expect("canonical root");
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("q".repeat(64)).expect("credential");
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
        .apply_migrations(&target, &resource_migration_set().expect("migration"))
        .expect("apply migration");

    let mut inspect = catalog.connect(&target).expect("inspect connection");
    inspect
        .batch_execute(
            "INSERT INTO yichen_resource.identities(
                 resource_id, state, created_at_unix_ms, updated_at_unix_ms, revision
             ) OVERRIDING SYSTEM VALUE VALUES
                 (701, 'active', 1, 1, 1),
                 (702, 'active', 1, 1, 1);",
        )
        .expect("seed identities");

    let prepare_session = |session_id: &str, entry_id: &str, resource_id: u64, now_unix_ms: u64| {
        let source = yichen_resource::stage3_service::prepare_stage3_source_ref(
            yichen_resource::stage3_service::PrepareStage3SourceRefRequest {
                owner_id: "stage3-poison-owner".to_owned(),
                workspace_id: Some("stage3-poison-workspace".to_owned()),
                entry_id: entry_id.to_owned(),
                resource_id,
                subject: yichen_contracts::ResourceStage3Subject::Resource,
                credential_revision: 1,
                boundary_kind: yichen_contracts::ResourceBoundaryKind::SingleFile,
                primary_entry_ref: format!("{entry_id}.txt"),
                controlled_file_reference_id: format!("file-{entry_id}"),
                modified_at_unix_ms: 1,
            },
            b"bounded stage3 integration source",
            1_024,
        )
        .expect("source")
        .source;
        yichen_resource::stage3_service::prepare_stage3_session(
            yichen_resource::stage3_service::PrepareStage3SessionRequest {
                session_id: session_id.to_owned(),
                generation: 1,
                source,
                selection: yichen_resource::stage3_service::stage3_default_start_selection(),
                now_unix_ms,
            },
        )
        .expect("session")
    };
    let corrupt = prepare_session("stage3-corrupt-head", "corrupt-head", 701, 10);
    let valid = prepare_session("stage3-valid-next", "valid-next", 702, 20);

    for (session, stored_revision) in [(&corrupt, 2_i64), (&valid, 1_i64)] {
        let source_payload = serde_json::to_value(&session.source).expect("source payload");
        let session_payload = serde_json::to_value(session).expect("session payload");
        inspect
            .execute(
                "INSERT INTO yichen_resource.resource_stage3_sessions(
                     session_id, owner_id, workspace_id, resource_id, generation,
                     source_fence_sha256, source_payload, session_payload, state,
                     operation_ordinal, revision, idempotency_key,
                     created_at_unix_ms, updated_at_unix_ms
                 ) VALUES (
                     $1, $2, $3, $4, $5, $6, $7, $8, 'queued',
                     $9, $10, $11, $12, $13
                 )",
                &[
                    &session.session_id,
                    &session.owner_id,
                    &session.workspace_id,
                    &i64::try_from(session.resource_id).expect("resource id"),
                    &i64::try_from(session.generation).expect("generation"),
                    &session.source.source_fence_sha256,
                    &source_payload,
                    &session_payload,
                    &i64::try_from(session.operation_ordinal).expect("ordinal"),
                    &stored_revision,
                    &format!("command-{}", session.session_id),
                    &i64::try_from(session.created_at_unix_ms).expect("created"),
                    &i64::try_from(session.updated_at_unix_ms).expect("updated"),
                ],
            )
            .expect("insert session");
    }

    let store = PostgresResourceIdentityStore::new(catalog.connect(&target).expect("store"));
    let claim = store
        .claim_next_stage3_execution(
            &yichen_resource::stage3_storage::ClaimStage3ExecutionRequest {
                owner_id: "stage3-poison-owner".to_owned(),
                worker_id: "stage3-worker".to_owned(),
                execution_token: "stage3-token".to_owned(),
                now_unix_ms: 100,
                lease_expires_at_unix_ms: 10_100,
            },
        )
        .expect("claim")
        .expect("valid row after corrupt head");
    assert_eq!(claim.session.session_id, valid.session_id);

    let quarantined = inspect
        .query_one(
            "SELECT state, execution_worker_id, execution_token, execution_epoch,
                    execution_lease_expires_at_unix_ms, resume_attempt_count
             FROM yichen_resource.resource_stage3_sessions
             WHERE owner_id = $1 AND session_id = $2",
            &[&corrupt.owner_id, &corrupt.session_id],
        )
        .expect("quarantined row");
    assert_eq!(quarantined.get::<_, String>("state"), "failed");
    assert_eq!(
        quarantined.get::<_, Option<String>>("execution_worker_id"),
        None
    );
    assert_eq!(
        quarantined.get::<_, Option<String>>("execution_token"),
        None
    );
    assert_eq!(quarantined.get::<_, i64>("execution_epoch"), 0);
    assert_eq!(
        quarantined.get::<_, Option<i64>>("execution_lease_expires_at_unix_ms"),
        None
    );
    assert_eq!(quarantined.get::<_, i64>("resume_attempt_count"), 0);
    assert_eq!(
        inspect
            .query_one(
                "SELECT count(*) AS count
                 FROM yichen_resource.resource_stage3_execution_quarantine
                 WHERE owner_id = $1 AND session_id = $2",
                &[&corrupt.owner_id, &corrupt.session_id],
            )
            .expect("quarantine record")
            .get::<_, i64>("count"),
        1
    );
    let cancel = inspect
        .query_one(
            "SELECT target_kind, target_id, status
             FROM yichen_resource.resource_workbench_cancel_outbox
             WHERE owner_id = $1 AND target_kind = 'stage3_session' AND target_id = $2",
            &[&corrupt.owner_id, &corrupt.session_id],
        )
        .expect("cancel outbox record");
    assert_eq!(cancel.get::<_, String>("target_kind"), "stage3_session");
    assert_eq!(cancel.get::<_, String>("target_id"), corrupt.session_id);
    assert_eq!(cancel.get::<_, String>("status"), "pending");

    inspect
        .execute(
            "UPDATE yichen_resource.resource_stage3_sessions
             SET state = 'queued',
                 session_payload = jsonb_set(session_payload, '{state}', '\"queued\"'::jsonb, true)
             WHERE owner_id = $1 AND session_id = $2",
            &[&corrupt.owner_id, &corrupt.session_id],
        )
        .expect("replay corrupt row");
    assert!(
        store
            .claim_next_stage3_execution(
                &yichen_resource::stage3_storage::ClaimStage3ExecutionRequest {
                    owner_id: "stage3-poison-owner".to_owned(),
                    worker_id: "stage3-worker-2".to_owned(),
                    execution_token: "stage3-token-2".to_owned(),
                    now_unix_ms: 200,
                    lease_expires_at_unix_ms: 10_200,
                },
            )
            .expect("idempotent quarantine replay")
            .is_none()
    );
    assert_eq!(
        inspect
            .query_one(
                "SELECT count(*) AS count
                 FROM yichen_resource.resource_stage3_execution_quarantine
                 WHERE owner_id = $1 AND session_id = $2",
                &[&corrupt.owner_id, &corrupt.session_id],
            )
            .expect("single quarantine record")
            .get::<_, i64>("count"),
        1
    );

    drop(store);
    drop(inspect);
    manager.stop(StopReason::ApplicationShutdown).expect("stop");
    fs::remove_dir_all(root).expect("cleanup");
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn foreign_runtime_rebinds_pristine_stage1_work_and_freezes_claimed_work() {
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime environment variable"),
    )
    .canonicalize()
    .expect("runtime");
    let root = std::env::temp_dir().join(format!(
        "yichen-resource-rebind-real-{}-{}",
        std::process::id(),
        TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).expect("root");
    let root = root.canonicalize().expect("canonical root");
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("b".repeat(64)).expect("credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("cluster");
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start");
    let key = WorkspaceDatabaseKey::new("c".repeat(32)).expect("key");
    let target = DatabaseTarget::workspace(&key);
    let catalog = manager.database_catalog().expect("catalog");
    catalog.ensure_workspace_database(&key).expect("database");
    catalog
        .apply_migrations(&target, &resource_migration_set().expect("migration"))
        .expect("apply migration");
    let store = PostgresResourceIdentityStore::new(catalog.connect(&target).expect("connect"));

    let owner_id = "resource-restart-rebind-owner";
    let old_session_id = "resource-restart-old-session";
    let current_session_id = "resource-restart-current-session";
    let binding = ResourceIndexExecutionBinding {
        target_id: RESOURCE_INDEX_EXECUTION_TARGET_ID.to_owned(),
        intent: ResourceIndexModelBindingIntent::UseDefault,
        revision: 1,
        updated_at_unix_ms: 5_000,
    };
    let awaiting_snapshot =
        ResourceIndexExecutionSnapshot::awaiting_default(&binding, "a".repeat(64));
    let frozen_snapshot = ResourceIndexExecutionSnapshot::frozen(
        &binding,
        "a".repeat(64),
        LlmToolboxRoute {
            channel_id: "restart-channel".to_owned(),
            model_id: "restart-model".to_owned(),
            definition_fingerprint: "d".repeat(64),
        },
    );
    let pristine_batch = ResourceManagerIndexBatch {
        batch_id: "resource-restart-pristine-batch".to_owned(),
        prompt: "Restart pristine work".to_owned(),
        engine_selector: yichen_contracts::ResourceIndexBatchEngineSelector::Legacy,
        stage1_direct_prompt_catalog: None,
        execution_mode: yichen_contracts::ResourceIndexStageExecutionMode::LegacyMonolith,
        stage_workflow: None,
        fact_review_rerun: None,
        stage1_direct_target_plan: None,
        fact_reindex_entries: Vec::new(),
        scheme_revision: 1,
        default_max_output_tokens: yichen_contracts::RESOURCE_INDEX_DEFAULT_MAX_OUTPUT_TOKENS,
        custom_fields: Vec::new(),
        prompt_catalog: None,
        pipeline_snapshot: None,
        execution_snapshot: awaiting_snapshot,
        resolved_llm_route: None,
        force: true,
        stage1_structure_only: false,
        status: ResourceManagerIndexRunStatus::WaitingForChannel,
        resource_count: 1,
        created_at_unix_ms: 5_000,
        updated_at_unix_ms: 5_000,
    };
    pristine_batch.validate().expect("pristine batch");
    let pristine_run = ResourceManagerIndexRun {
        run_id: "resource-restart-pristine-run".to_owned(),
        batch_id: pristine_batch.batch_id.clone(),
        entry_id: "resource-restart-pristine-entry".to_owned(),
        expected_revision: 1,
        status: ResourceManagerIndexRunStatus::WaitingForChannel,
        error_code: None,
        llm_invocation: None,
        stage1_direct_target_plan: None,
        created_at_unix_ms: 5_000,
        updated_at_unix_ms: 5_000,
    };
    pristine_run.validate().expect("pristine run");
    let claimed_batch = ResourceManagerIndexBatch {
        batch_id: "resource-restart-claimed-batch".to_owned(),
        prompt: "Restart claimed work".to_owned(),
        execution_snapshot: frozen_snapshot,
        status: ResourceManagerIndexRunStatus::Running,
        ..pristine_batch.clone()
    };
    claimed_batch.validate().expect("claimed batch");
    let claimed_run = ResourceManagerIndexRun {
        run_id: "resource-restart-claimed-run".to_owned(),
        batch_id: claimed_batch.batch_id.clone(),
        entry_id: "resource-restart-claimed-entry".to_owned(),
        status: ResourceManagerIndexRunStatus::Running,
        ..pristine_run.clone()
    };
    claimed_run.validate().expect("claimed run");
    let pristine_batch_payload = serde_json::to_string(&pristine_batch).expect("batch payload");
    let pristine_run_payload = serde_json::to_string(&pristine_run).expect("run payload");
    let claimed_batch_payload = serde_json::to_string(&claimed_batch).expect("batch payload");
    let claimed_run_payload = serde_json::to_string(&claimed_run).expect("run payload");

    let mut seed = catalog.connect(&target).expect("seed connect");
    for (batch, payload, status) in [
        (&pristine_batch, &pristine_batch_payload, 2_i16),
        (&claimed_batch, &claimed_batch_payload, 1_i16),
    ] {
        seed.execute(
            "INSERT INTO yichen_resource.index_batches
             (batch_id, owner_id, runtime_session_id, status, force, prompt,
              resource_count, payload, created_at_unix_ms, updated_at_unix_ms)
             VALUES ($1, $2, $3, $4, TRUE, $5, 1, ($6::text)::jsonb, 5000, 5000)",
            &[
                &batch.batch_id,
                &owner_id,
                &old_session_id,
                &status,
                &batch.prompt,
                payload,
            ],
        )
        .expect("seed batch");
        seed.execute(
            "INSERT INTO yichen_resource.index_batch_controls
             (batch_id, state, revision, last_feedback_code, updated_at_unix_ms)
             VALUES ($1, 0, 1, NULL, 5000)",
            &[&batch.batch_id],
        )
        .expect("seed control");
    }
    seed.execute(
        "INSERT INTO yichen_resource.index_runs
         (run_id, batch_id, entry_id, expected_revision, status, error_code,
          payload, created_at_unix_ms, updated_at_unix_ms, attempt_count)
         VALUES ($1, $2, $3, 1, 2, NULL, ($4::text)::jsonb, 5000, 5000, 0)",
        &[
            &pristine_run.run_id,
            &pristine_run.batch_id,
            &pristine_run.entry_id,
            &pristine_run_payload,
        ],
    )
    .expect("seed pristine run");
    seed.execute(
        "INSERT INTO yichen_resource.index_runs
         (run_id, batch_id, entry_id, expected_revision, status, error_code,
          payload, claim_source_snapshot, created_at_unix_ms, updated_at_unix_ms,
          attempt_count, worker_id, lease_expires_at_unix_ms)
         VALUES ($1, $2, $3, 1, 1, NULL, ($4::text)::jsonb, '{}'::jsonb,
                 5000, 5000, 1, 'resource-restart-old-worker', 7000)",
        &[
            &claimed_run.run_id,
            &claimed_run.batch_id,
            &claimed_run.entry_id,
            &claimed_run_payload,
        ],
    )
    .expect("seed claimed run");
    for (run, stage_id, stage_label) in [
        (
            &pristine_run,
            "resource.index_waiting_for_channel",
            "Waiting for channel",
        ),
        (&claimed_run, "resource.index_running", "Running"),
    ] {
        seed.execute(
            "INSERT INTO yichen_resource.index_run_progress
             (run_id, batch_id, current_stage_id, current_stage_label,
              total_steps, completed_steps, waiting_reason, last_feedback_code,
              exact_error_path, revision, updated_at_unix_ms)
             VALUES ($1, $2, $3, $4, 1, 0, NULL, NULL, NULL, 1, 5000)",
            &[&run.run_id, &run.batch_id, &stage_id, &stage_label],
        )
        .expect("seed progress");
    }
    drop(seed);

    assert_eq!(
        store
            .freeze_foreign_session_index_work(owner_id, current_session_id, 6_000)
            .expect("reconcile foreign work"),
        1,
        "only the claimed run is frozen"
    );
    let mut inspect = catalog.connect(&target).expect("inspect connect");
    let pristine = inspect
        .query_one(
            "SELECT b.runtime_session_id, b.status, c.revision, c.last_feedback_code,
                    r.status AS run_status, r.attempt_count, r.error_code,
                    r.payload::text AS run_payload, p.current_stage_id,
                    p.revision AS progress_revision
             FROM yichen_resource.index_batches b
             JOIN yichen_resource.index_batch_controls c ON c.batch_id = b.batch_id
             JOIN yichen_resource.index_runs r ON r.batch_id = b.batch_id
             JOIN yichen_resource.index_run_progress p ON p.run_id = r.run_id
             WHERE b.batch_id = $1",
            &[&pristine_batch.batch_id],
        )
        .expect("inspect pristine work");
    assert_eq!(
        pristine.get::<_, String>("runtime_session_id"),
        current_session_id
    );
    assert_eq!(pristine.get::<_, i16>("status"), 2);
    assert_eq!(pristine.get::<_, i16>("run_status"), 2);
    assert_eq!(pristine.get::<_, i32>("attempt_count"), 0);
    assert!(pristine.get::<_, Option<String>>("error_code").is_none());
    assert_eq!(pristine.get::<_, i64>("revision"), 1);
    assert!(
        pristine
            .get::<_, Option<String>>("last_feedback_code")
            .is_none()
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&pristine.get::<_, String>("run_payload"))
            .expect("persisted run value"),
        serde_json::to_value(&pristine_run).expect("run value")
    );
    assert_eq!(
        pristine.get::<_, String>("current_stage_id"),
        "resource.index_waiting_for_channel"
    );
    assert_eq!(pristine.get::<_, i64>("progress_revision"), 1);

    let claimed = inspect
        .query_one(
            "SELECT b.runtime_session_id, b.status, c.last_feedback_code,
                    r.status AS run_status, r.error_code, p.current_stage_id
             FROM yichen_resource.index_batches b
             JOIN yichen_resource.index_batch_controls c ON c.batch_id = b.batch_id
             JOIN yichen_resource.index_runs r ON r.batch_id = b.batch_id
             JOIN yichen_resource.index_run_progress p ON p.run_id = r.run_id
             WHERE b.batch_id = $1",
            &[&claimed_batch.batch_id],
        )
        .expect("inspect claimed work");
    assert_eq!(
        claimed.get::<_, String>("runtime_session_id"),
        old_session_id
    );
    assert_eq!(claimed.get::<_, i16>("status"), 4);
    assert_eq!(claimed.get::<_, i16>("run_status"), 4);
    assert_eq!(
        claimed.get::<_, Option<String>>("error_code").as_deref(),
        Some("resource.index_restart_frozen")
    );
    assert_eq!(
        claimed
            .get::<_, Option<String>>("last_feedback_code")
            .as_deref(),
        Some("resource.index_restart_frozen")
    );
    assert_eq!(
        claimed.get::<_, String>("current_stage_id"),
        "resource.index_restart_frozen"
    );
    drop(inspect);
    assert_eq!(
        store
            .next_ready_index_batch(owner_id, current_session_id, 6_001)
            .expect("load rebound work")
            .expect("rebound batch remains schedulable")
            .batch_id,
        pristine_batch.batch_id
    );

    drop(store);
    manager.stop(StopReason::ApplicationShutdown).expect("stop");
    fs::remove_dir_all(root).expect("cleanup");
}
