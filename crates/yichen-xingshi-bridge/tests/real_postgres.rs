use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use yichen_contracts::{
    CollectionQueryRequest, ConfirmationBinding, PageRequest, ResourceBoundaryKind,
    ResourceExplorerListRequest, ResourceFactCount, ResourceIndexAuthorizationConfirmRequest,
    ResourceIndexAuthorizationMode, ResourceIndexAuthorizationPlanRequest,
    ResourceIndexAuthorizationStatus, ResourceLocalFacts, ResourceLocalFactsStatus, SafeValue,
    XingshiKnowledgeReviewAction, XingshiKnowledgeReviewBatchRequest, XingshiKnowledgeReviewItem,
    XingshiKnowledgeSourceKind, XingshiKnowledgeSubmission, XingshiPendingKnowledgeStatus,
    XingshiPendingKnowledgeSubmission, XingshiResourceFactSubmission,
    XingshiResourceIndexClaimRequest, XingshiResourceIndexCompletion, XingshiResourceIndexStatus,
};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;
use yichen_xingshi_bridge::{
    KnowledgeReviewAuthorizationGate, PostgresXingshiKnowledgeStore, PostgresXingshiResourceStore,
    ResourceIndexAuthorizationErrorKind, ResourceIndexAuthorizationPlanner,
    XingshiKnowledgeErrorKind, XingshiResourceErrorKind, XingshiResourceFactPort,
    xingshi_knowledge_migration_set, xingshi_resource_migration_set,
};

static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime"]
fn resource_facts_and_single_primary_folder_are_persisted() {
    let runtime = PathBuf::from(
        std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime environment variable"),
    )
    .canonicalize()
    .expect("runtime");
    let root = std::env::temp_dir().join(format!(
        "yichen-xingshi-real-{}-{}",
        std::process::id(),
        TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&root).expect("root");
    let root = root.canonicalize().expect("canonical root");
    let cluster = root.join("cluster");
    let credential = BootstrapCredential::from_secret("x".repeat(64)).expect("credential");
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
            &xingshi_resource_migration_set().expect("migration"),
        )
        .expect("apply migration");
    catalog
        .apply_migrations(
            &target,
            &xingshi_knowledge_migration_set().expect("knowledge migration"),
        )
        .expect("apply knowledge migration");
    let store = PostgresXingshiResourceStore::new(catalog.connect(&target).expect("connect"));
    let knowledge =
        PostgresXingshiKnowledgeStore::new(catalog.connect(&target).expect("knowledge connect"));

    let first = submission(2, 100, 1_000);
    let record = store
        .submit_local_fact_batch(std::slice::from_ref(&first))
        .expect("submit fact batch")
        .remove(0);
    assert_eq!(
        record.index_status,
        XingshiResourceIndexStatus::PendingIndex
    );
    assert_eq!(record.indexed_at_unix_ms, None);
    assert_eq!(record.local_facts.total_size_bytes, 3);
    let stale = submission(1, 100, 1_001);
    assert_eq!(
        store
            .submit_local_facts(&stale)
            .expect_err("stale credential facts")
            .kind(),
        XingshiResourceErrorKind::StaleFacts
    );
    let mut third = submission(1, 100, 1_002);
    third.resource_id = 3;
    third.credential_ref = "c".repeat(64);
    third.local_facts.resource_id = 3;
    assert_eq!(
        store
            .submit_local_fact_batch(&[stale.clone(), third])
            .expect_err("atomic stale batch")
            .kind(),
        XingshiResourceErrorKind::StaleFacts
    );
    assert!(
        store
            .resource("workspace-main", 3)
            .expect("third lookup")
            .is_none()
    );

    let mut control = catalog.connect(&target).expect("control connection");
    control
        .execute(
            "UPDATE yichen_xingshi.resource_index_entries
             SET index_status = 'indexed', indexed_at_unix_ms = 200,
                 indexed_revision = 2, revision = revision + 1
             WHERE workspace_id = 'workspace-main' AND resource_id = 1",
            &[],
        )
        .expect("mark indexed");
    let metadata_only = store
        .submit_local_facts(&submission(3, 100, 1_003))
        .expect("refresh credential metadata only");
    assert_eq!(
        metadata_only.index_status,
        XingshiResourceIndexStatus::Indexed
    );
    let mut changed = submission(4, 300, 1_004);
    changed.index_output_refs = vec!["index/summary.json".to_owned()];
    let changed = store.submit_local_facts(&changed).expect("refresh facts");
    assert_eq!(
        changed.index_status,
        XingshiResourceIndexStatus::UpdateRequired
    );
    assert_eq!(changed.indexed_at_unix_ms, Some(200));
    assert_eq!(changed.index_output_refs, vec!["index/summary.json"]);

    let root_folder = store
        .create_folder("workspace-main", None, "Books", 2_000)
        .expect("root folder");
    let child_folder = store
        .create_folder(
            "workspace-main",
            Some(root_folder.folder_id),
            "Research",
            2_001,
        )
        .expect("child folder");
    let membership = store
        .assign_primary_folder("workspace-main", 1, root_folder.folder_id, None, 2_002)
        .expect("first folder assignment");
    assert_eq!(
        store
            .assign_primary_folder("workspace-main", 1, child_folder.folder_id, None, 2_003,)
            .expect_err("second primary insert")
            .kind(),
        XingshiResourceErrorKind::FolderConflict
    );
    let moved = store
        .assign_primary_folder(
            "workspace-main",
            1,
            child_folder.folder_id,
            Some(membership.revision),
            2_004,
        )
        .expect("revisioned folder move");
    assert_eq!(moved.folder_id, child_folder.folder_id);
    assert_eq!(
        store
            .move_folder(
                "workspace-main",
                root_folder.folder_id,
                root_folder.revision,
                Some(child_folder.folder_id),
                2_005,
            )
            .expect_err("folder cycle")
            .kind(),
        XingshiResourceErrorKind::FolderCycle
    );

    let root_page = store
        .query_resource_folders("workspace-main", &query(None, 20))
        .expect("root folder query");
    assert_eq!(root_page.page.items.len(), 1);
    assert!(root_page.page.items[0].has_children);
    let child_page = store
        .query_resource_folders(
            "workspace-main",
            &CollectionQueryRequest {
                parent_id: Some(format!("folder-{}", root_folder.folder_id)),
                ..query(None, 20)
            },
        )
        .expect("child folder query");
    assert_eq!(child_page.page.items.len(), 1);

    let in_child = store
        .query_resources(&ResourceExplorerListRequest {
            workspace_id: "workspace-main".to_owned(),
            folder_id: Some(child_folder.folder_id),
            include_all_folders: false,
            query: query(None, 20),
        })
        .expect("folder resource query");
    assert_eq!(in_child.page.items.len(), 1);
    assert_eq!(
        in_child.page.items[0]
            .cells
            .iter()
            .find(|cell| cell.field_id == "resource.display_name")
            .and_then(|cell| cell.value.as_ref()),
        Some(&SafeValue::String("Paper".to_owned()))
    );

    let mut second = submission(1, 400, 2_006);
    second.resource_id = 2;
    second.credential_ref = "b".repeat(64);
    second.display_name = "Notes".to_owned();
    second.primary_entry_ref = "notes.txt".to_owned();
    second.local_facts.resource_id = 2;
    second.local_facts.primary_file_name = "notes.txt".to_owned();
    second.local_facts.primary_extension = Some("txt".to_owned());
    second.local_facts.primary_media_type = Some("text/plain".to_owned());
    second.local_facts.extension_counts[0].value = "txt".to_owned();
    second.local_facts.media_type_counts[0].value = "text/plain".to_owned();
    store.submit_local_facts(&second).expect("second resource");
    let first_page = store
        .query_resources(&ResourceExplorerListRequest {
            workspace_id: "workspace-main".to_owned(),
            folder_id: None,
            include_all_folders: true,
            query: query(None, 1),
        })
        .expect("first page");
    assert_eq!(first_page.page.items.len(), 1);
    assert_eq!(first_page.page.next_cursor.as_deref(), Some("1"));
    let second_page = store
        .query_resources(&ResourceExplorerListRequest {
            workspace_id: "workspace-main".to_owned(),
            folder_id: None,
            include_all_folders: true,
            query: query(first_page.page.next_cursor, 1),
        })
        .expect("second page");
    assert_eq!(second_page.page.items.len(), 1);
    assert_eq!(second_page.page.next_cursor, None);

    let unfiled = store
        .query_resources(&ResourceExplorerListRequest {
            workspace_id: "workspace-main".to_owned(),
            folder_id: None,
            include_all_folders: false,
            query: query(None, 20),
        })
        .expect("unfiled query");
    assert_eq!(unfiled.page.items.len(), 1);
    assert_eq!(unfiled.page.items[0].item_id, "resource-2");

    let authorization = ResourceIndexAuthorizationPlanner::default();
    let explicit_plan = authorization
        .plan(
            ResourceIndexAuthorizationPlanRequest {
                resource_ids: vec![1, 2],
                select_all_query: None,
                mode: ResourceIndexAuthorizationMode::UserConfirmedBatch,
            },
            "workspace-main",
            &store,
            3_000,
        )
        .expect("explicit authorization plan");
    let mut invalid_binding = explicit_plan.binding.clone();
    invalid_binding.plan_version = 2;
    assert_eq!(
        authorization
            .confirm(
                &ResourceIndexAuthorizationConfirmRequest {
                    binding: invalid_binding,
                },
                "workspace-main",
                &store,
                3_001,
            )
            .expect_err("mismatched plan is rejected")
            .kind(),
        ResourceIndexAuthorizationErrorKind::BindingMismatch
    );
    assert_eq!(
        authorization
            .confirm(
                &ResourceIndexAuthorizationConfirmRequest {
                    binding: explicit_plan.binding,
                },
                "workspace-main",
                &store,
                3_002,
            )
            .expect_err("failed confirmation consumes the plan")
            .kind(),
        ResourceIndexAuthorizationErrorKind::PlanUnavailable
    );

    let select_all_plan = authorization
        .plan(
            ResourceIndexAuthorizationPlanRequest {
                resource_ids: Vec::new(),
                select_all_query: Some(ResourceExplorerListRequest {
                    workspace_id: "workspace-main".to_owned(),
                    folder_id: None,
                    include_all_folders: true,
                    query: query(None, 1),
                }),
                mode: ResourceIndexAuthorizationMode::LlmDelegatedBatch,
            },
            "workspace-main",
            &store,
            4_000,
        )
        .expect("select-all authorization plan");
    assert_eq!(select_all_plan.resource_ids, vec![1, 2]);
    let batch = authorization
        .confirm(
            &ResourceIndexAuthorizationConfirmRequest {
                binding: select_all_plan.binding,
            },
            "workspace-main",
            &store,
            4_001,
        )
        .expect("authorize current batch");
    assert_eq!(
        batch.mode,
        ResourceIndexAuthorizationMode::LlmDelegatedBatch
    );
    assert_eq!(batch.status, ResourceIndexAuthorizationStatus::Authorized);
    assert_eq!(batch.resource_count, 2);
    assert_eq!(
        store
            .authorization_resource_ids(&batch.batch_id, "workspace-main")
            .expect("authorization items"),
        vec![1, 2]
    );
    assert_eq!(
        store
            .expire_authorization_batches(batch.expires_at_unix_ms)
            .expect("expire authorization"),
        1
    );
    assert_eq!(
        store
            .authorization_batch(&batch.batch_id, "workspace-main")
            .expect("authorization lookup")
            .expect("authorization record")
            .status,
        ResourceIndexAuthorizationStatus::Expired
    );

    let index_plan = authorization
        .plan(
            ResourceIndexAuthorizationPlanRequest {
                resource_ids: vec![2],
                select_all_query: None,
                mode: ResourceIndexAuthorizationMode::UserConfirmedBatch,
            },
            "workspace-main",
            &store,
            5_000,
        )
        .expect("index authorization plan");
    let index_batch = authorization
        .confirm(
            &ResourceIndexAuthorizationConfirmRequest {
                binding: index_plan.binding,
            },
            "workspace-main",
            &store,
            5_001,
        )
        .expect("index authorization batch");
    let claimed = store
        .claim_authorized_index_resource(&XingshiResourceIndexClaimRequest {
            workspace_id: "workspace-main".to_owned(),
            authorization_batch_id: index_batch.batch_id.clone(),
            run_id: "resource-index-run-01".to_owned(),
            claimed_at_unix_ms: 5_002,
        })
        .expect("claim pending resource")
        .expect("pending resource");
    assert_eq!(claimed.resource_id, 2);
    assert_eq!(claimed.index_status, XingshiResourceIndexStatus::Indexing);
    let mut indexed_facts = claimed.local_facts.clone();
    indexed_facts.credential_revision = 2;
    indexed_facts.inspected_at_unix_ms = 5_003;
    let indexed = store
        .complete_index(&XingshiResourceIndexCompletion {
            workspace_id: "workspace-main".to_owned(),
            authorization_batch_id: index_batch.batch_id.clone(),
            resource_id: 2,
            expected_revision: claimed.revision,
            credential_revision: 2,
            local_facts: indexed_facts,
            index_output_refs: vec!["notes-index.json".to_owned()],
            index_cache_summary: serde_json::json!({"result_count": 2}),
            run_id: "resource-index-run-01".to_owned(),
            indexed_at_unix_ms: 5_003,
        })
        .expect("complete resource index");
    assert_eq!(indexed.index_status, XingshiResourceIndexStatus::Indexed);
    assert_eq!(indexed.indexed_at_unix_ms, Some(5_003));
    assert_eq!(indexed.indexed_revision, Some(2));
    assert_eq!(indexed.index_output_refs, vec!["notes-index.json"]);
    assert!(
        store
            .claim_authorized_index_resource(&XingshiResourceIndexClaimRequest {
                workspace_id: "workspace-main".to_owned(),
                authorization_batch_id: index_batch.batch_id,
                run_id: "resource-index-run-02".to_owned(),
                claimed_at_unix_ms: 5_004,
            })
            .expect_err("completed authorization cannot be reused")
            .kind()
            == XingshiResourceErrorKind::AuthorizationConflict
    );

    let mut metadata_only = second.clone();
    metadata_only.credential_revision = 3;
    metadata_only.local_facts.credential_revision = 3;
    metadata_only.local_facts.inspected_at_unix_ms = 5_005;
    metadata_only.submitted_at_unix_ms = 5_005;
    metadata_only.index_output_refs = vec!["notes-index.json".to_owned()];
    let metadata_only = store
        .submit_local_facts(&metadata_only)
        .expect("refresh generated credential revision");
    assert_eq!(
        metadata_only.index_status,
        XingshiResourceIndexStatus::Indexed
    );

    let mut modified = second.clone();
    modified.credential_revision = 4;
    modified.local_facts.credential_revision = 4;
    modified.local_facts.effective_modified_at_unix_ms = Some(5_004);
    modified.local_facts.inspected_at_unix_ms = 5_006;
    modified.submitted_at_unix_ms = 5_006;
    modified.index_output_refs = vec!["notes-index.json".to_owned()];
    let modified = store
        .submit_local_facts(&modified)
        .expect("mark source modification");
    assert_eq!(
        modified.index_status,
        XingshiResourceIndexStatus::UpdateRequired
    );
    let update_plan = authorization
        .plan(
            ResourceIndexAuthorizationPlanRequest {
                resource_ids: vec![2],
                select_all_query: None,
                mode: ResourceIndexAuthorizationMode::UserConfirmedBatch,
            },
            "workspace-main",
            &store,
            5_007,
        )
        .expect("incremental authorization plan");
    let update_batch = authorization
        .confirm(
            &ResourceIndexAuthorizationConfirmRequest {
                binding: update_plan.binding,
            },
            "workspace-main",
            &store,
            5_008,
        )
        .expect("incremental authorization batch");
    let updating = store
        .claim_authorized_index_resource(&XingshiResourceIndexClaimRequest {
            workspace_id: "workspace-main".to_owned(),
            authorization_batch_id: update_batch.batch_id.clone(),
            run_id: "resource-index-update-01".to_owned(),
            claimed_at_unix_ms: 5_009,
        })
        .expect("claim modified resource")
        .expect("modified resource");
    assert_eq!(updating.index_status, XingshiResourceIndexStatus::Updating);
    let mut updated_facts = updating.local_facts.clone();
    updated_facts.credential_revision = 5;
    updated_facts.inspected_at_unix_ms = 5_010;
    let updated = store
        .complete_index(&XingshiResourceIndexCompletion {
            workspace_id: "workspace-main".to_owned(),
            authorization_batch_id: update_batch.batch_id,
            resource_id: 2,
            expected_revision: updating.revision,
            credential_revision: 5,
            local_facts: updated_facts,
            index_output_refs: vec![
                "notes-index-2.json".to_owned(),
                "notes-index.json".to_owned(),
            ],
            index_cache_summary: serde_json::json!({"mode": "incremental_update"}),
            run_id: "resource-index-update-01".to_owned(),
            indexed_at_unix_ms: 5_010,
        })
        .expect("complete incremental index");
    assert_eq!(updated.index_status, XingshiResourceIndexStatus::Indexed);
    assert_eq!(
        updated.index_output_refs,
        vec!["notes-index-2.json", "notes-index.json"]
    );

    let candidate = pending_submission("candidate-resource-1", "Candidate content", 6_000);
    let pending = knowledge
        .submit_pending(&candidate)
        .expect("pending knowledge");
    assert_eq!(
        pending.review_status,
        XingshiPendingKnowledgeStatus::Pending
    );
    assert_eq!(
        knowledge
            .submit_pending(&candidate)
            .expect("idempotent candidate")
            .pending_id,
        pending.pending_id
    );
    let mut conflicting = candidate.clone();
    conflicting.content_text = "Different content".to_owned();
    assert_eq!(
        knowledge
            .submit_pending(&conflicting)
            .expect_err("candidate conflict")
            .kind(),
        XingshiKnowledgeErrorKind::IdempotencyConflict
    );
    let approval = XingshiKnowledgeSubmission {
        workspace_id: "workspace-main".to_owned(),
        stable_key: "knowledge-resource-1".to_owned(),
        title: "Reviewed knowledge".to_owned(),
        content_text: "Approved candidate content.".to_owned(),
        content_payload: serde_json::json!({"kind": "fact"}),
        source_refs: vec![
            format!("pending-{}", pending.pending_id),
            "resource-1".to_owned(),
        ],
        tags: vec!["example".to_owned(), "paper".to_owned()],
        extensions: serde_json::json!({}),
        submitted_at_unix_ms: 6_100,
    };
    let (approved, formal) = knowledge
        .approve_pending(pending.pending_id, pending.revision, &approval, 6_100)
        .expect("approve candidate");
    assert_eq!(
        approved.review_status,
        XingshiPendingKnowledgeStatus::Approved
    );
    assert_eq!(formal.version, 1);
    assert_eq!(
        knowledge
            .knowledge("workspace-main", formal.knowledge_id)
            .expect("knowledge lookup")
            .expect("formal knowledge")
            .stable_key,
        "knowledge-resource-1"
    );

    let rollback_candidate =
        pending_submission("candidate-resource-rollback", "Rollback candidate", 6_200);
    let rollback_pending = knowledge
        .submit_pending(&rollback_candidate)
        .expect("rollback candidate");
    let mut duplicate_formal = approval;
    duplicate_formal.source_refs = vec![
        format!("pending-{}", rollback_pending.pending_id),
        "resource-1".to_owned(),
    ];
    duplicate_formal.submitted_at_unix_ms = 6_201;
    assert_eq!(
        knowledge
            .approve_pending(
                rollback_pending.pending_id,
                rollback_pending.revision,
                &duplicate_formal,
                6_201,
            )
            .expect_err("formal conflict rolls back")
            .kind(),
        XingshiKnowledgeErrorKind::KnowledgeConflict
    );
    assert_eq!(
        knowledge
            .pending("workspace-main", rollback_pending.pending_id)
            .expect("rollback lookup")
            .expect("pending remains")
            .review_status,
        XingshiPendingKnowledgeStatus::Pending
    );
    let mut parse_candidate = pending_submission(
        "candidate-resource-parse",
        "Knowledge extracted from a parse artifact.",
        6_300,
    );
    parse_candidate.source_kind = XingshiKnowledgeSourceKind::ResourceParse;
    parse_candidate.source_ref = "resource-1-parse".to_owned();
    parse_candidate.material_refs = vec!["book-segments.json".to_owned()];
    let parse_pending = knowledge
        .submit_pending(&parse_candidate)
        .expect("parse candidate");
    let reject_candidate = knowledge
        .submit_pending(&pending_submission(
            "candidate-resource-reject",
            "Candidate rejected by the user batch.",
            6_301,
        ))
        .expect("reject candidate");
    let reviewed = knowledge
        .review_batch(&XingshiKnowledgeReviewBatchRequest {
            workspace_id: "workspace-main".to_owned(),
            items: vec![
                XingshiKnowledgeReviewItem {
                    pending_id: parse_pending.pending_id,
                    expected_revision: parse_pending.revision,
                    action: XingshiKnowledgeReviewAction::Approve,
                },
                XingshiKnowledgeReviewItem {
                    pending_id: reject_candidate.pending_id,
                    expected_revision: reject_candidate.revision,
                    action: XingshiKnowledgeReviewAction::Reject,
                },
            ],
            reviewed_at_unix_ms: 6_302,
        })
        .expect("review mixed batch");
    assert_eq!(reviewed.approved_count, 1);
    assert_eq!(reviewed.rejected_count, 1);
    assert_eq!(
        reviewed.outcomes[0].status,
        XingshiPendingKnowledgeStatus::Approved
    );
    assert!(reviewed.outcomes[0].knowledge_id.is_some());
    assert_eq!(
        reviewed.outcomes[1].status,
        XingshiPendingKnowledgeStatus::Rejected
    );
    assert!(reviewed.outcomes[1].knowledge_id.is_none());

    let atomic_first = knowledge
        .submit_pending(&pending_submission(
            "candidate-atomic-first",
            "First atomic candidate.",
            6_310,
        ))
        .expect("first atomic candidate");
    let atomic_second = knowledge
        .submit_pending(&pending_submission(
            "candidate-atomic-second",
            "Second atomic candidate.",
            6_311,
        ))
        .expect("second atomic candidate");
    let atomic_error = knowledge
        .review_batch(&XingshiKnowledgeReviewBatchRequest {
            workspace_id: "workspace-main".to_owned(),
            items: vec![
                XingshiKnowledgeReviewItem {
                    pending_id: atomic_first.pending_id,
                    expected_revision: atomic_first.revision,
                    action: XingshiKnowledgeReviewAction::Approve,
                },
                XingshiKnowledgeReviewItem {
                    pending_id: atomic_second.pending_id,
                    expected_revision: atomic_second.revision + 1,
                    action: XingshiKnowledgeReviewAction::Approve,
                },
            ],
            reviewed_at_unix_ms: 6_312,
        })
        .expect_err("stale item rolls back entire batch");
    assert_eq!(
        atomic_error.kind(),
        XingshiKnowledgeErrorKind::RevisionConflict
    );
    assert_eq!(
        knowledge
            .pending("workspace-main", atomic_first.pending_id)
            .expect("atomic rollback lookup")
            .expect("atomic first remains")
            .review_status,
        XingshiPendingKnowledgeStatus::Pending
    );
    let delegated_pending = knowledge
        .submit_pending(&pending_submission(
            "candidate-delegated-review",
            "Candidate approved through a one-time delegated grant.",
            6_320,
        ))
        .expect("delegated candidate");
    let delegated_request = XingshiKnowledgeReviewBatchRequest {
        workspace_id: "workspace-main".to_owned(),
        items: vec![XingshiKnowledgeReviewItem {
            pending_id: delegated_pending.pending_id,
            expected_revision: delegated_pending.revision,
            action: XingshiKnowledgeReviewAction::Approve,
        }],
        reviewed_at_unix_ms: 6_322,
    };
    let gate = KnowledgeReviewAuthorizationGate::default();
    gate.issue_user_batch(
        &ConfirmationBinding {
            plan_id: "delegated-review-plan".to_owned(),
            plan_version: 1,
            target_type: "xingshi.knowledge_review_llm".to_owned(),
            target_id: "delegated-selection".to_owned(),
            expected_revision: None,
        },
        "workspace-main",
        &[(delegated_pending.pending_id, delegated_pending.revision)],
        true,
        false,
        6_320,
        6_400,
    )
    .expect("delegated grant");
    let delegated = knowledge
        .review_authorized(&gate, "delegated-review-plan", &delegated_request, 6_322)
        .expect("authorized delegated review");
    assert_eq!(delegated.approved_count, 1);
    assert!(
        knowledge
            .review_authorized(&gate, "delegated-review-plan", &delegated_request, 6_323,)
            .is_err()
    );
    let pending_page = knowledge
        .query_pending("workspace-main", &query(None, 1))
        .expect("pending table query");
    assert_eq!(pending_page.view_id, "xingshi.pending_knowledge");
    assert_eq!(pending_page.page.items.len(), 1);
    assert_eq!(pending_page.page.next_cursor.as_deref(), Some("1"));
    let knowledge_page = knowledge
        .query_knowledge("workspace-main", &query(None, 20))
        .expect("knowledge table query");
    assert_eq!(knowledge_page.view_id, "xingshi.knowledge_base");
    assert_eq!(knowledge_page.page.items.len(), 3);

    drop(control);
    drop(knowledge);
    drop(store);
    manager.stop(StopReason::ApplicationShutdown).expect("stop");
    fs::remove_dir_all(root).expect("cleanup");
}

fn pending_submission(
    candidate_key: &str,
    content_text: &str,
    submitted_at_unix_ms: u64,
) -> XingshiPendingKnowledgeSubmission {
    XingshiPendingKnowledgeSubmission {
        workspace_id: "workspace-main".to_owned(),
        candidate_key: candidate_key.to_owned(),
        title: Some("Resource candidate".to_owned()),
        content_text: content_text.to_owned(),
        content_payload: serde_json::json!({}),
        source_kind: XingshiKnowledgeSourceKind::Resource,
        source_ref: "resource-1".to_owned(),
        source_detail: serde_json::json!({"anchor": "page-1"}),
        resource_id: Some(1),
        credential_revision: Some(2),
        content_anchor: Some("page-1".to_owned()),
        material_refs: vec!["index/page-1.json".to_owned()],
        task_id: Some("task-resource-1".to_owned()),
        run_id: Some("run-resource-1".to_owned()),
        extensions: serde_json::json!({}),
        submitted_at_unix_ms,
    }
}

fn query(cursor: Option<String>, limit: u32) -> CollectionQueryRequest {
    CollectionQueryRequest {
        page: PageRequest::new(cursor, limit).expect("page"),
        search: None,
        filters: Vec::new(),
        sorts: Vec::new(),
        parent_id: None,
    }
}

fn submission(
    credential_revision: u64,
    effective_modified_at_unix_ms: u64,
    submitted_at_unix_ms: u64,
) -> XingshiResourceFactSubmission {
    XingshiResourceFactSubmission {
        workspace_id: "workspace-main".to_owned(),
        credential_ref: "a".repeat(64),
        resource_id: 1,
        credential_revision,
        display_name: "Paper".to_owned(),
        resource_kind: ResourceBoundaryKind::SingleFile,
        primary_entry_ref: "paper.pdf".to_owned(),
        local_facts: ResourceLocalFacts {
            resource_id: 1,
            credential_revision,
            primary_file_name: "paper.pdf".to_owned(),
            primary_extension: Some("pdf".to_owned()),
            primary_media_type: Some("application/pdf".to_owned()),
            file_count: 1,
            directory_count: 0,
            total_size_bytes: 3,
            earliest_created_at_unix_ms: Some(50),
            effective_modified_at_unix_ms: Some(effective_modified_at_unix_ms),
            inspected_at_unix_ms: submitted_at_unix_ms,
            extension_counts: vec![ResourceFactCount {
                value: "pdf".to_owned(),
                count: 1,
            }],
            media_type_counts: vec![ResourceFactCount {
                value: "application/pdf".to_owned(),
                count: 1,
            }],
            status: ResourceLocalFactsStatus::Complete,
        },
        index_output_refs: Vec::new(),
        submitted_at_unix_ms,
    }
}
