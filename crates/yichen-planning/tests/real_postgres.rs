use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Barrier};

use postgres::Client;
use uuid::Uuid;
use yichen_contracts::*;
use yichen_planning::{
    PlanningErrorKind, PlanningScope, PostgresPlanningService, planning_migration_set,
};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey, MigrationSet,
};
use yichen_runtime::StopReason;
#[path = "support/manual_review.rs"]
mod manual_review;
#[path = "support/planning_projection.rs"]
mod planning_projection;

const NOW: u64 = 1_790_841_600_000;
struct TestRoot(PathBuf);
impl TestRoot {
    fn new() -> Self {
        let base =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../var/test/planning-postgres");
        fs::create_dir_all(&base).expect("test base");
        let base = base.canonicalize().expect("canonical base");
        let root = base.join(Uuid::new_v4().simple().to_string());
        fs::create_dir(&root).expect("isolated root");
        let root = root.canonicalize().expect("canonical root");
        assert!(root.starts_with(base));
        Self(root)
    }
}
impl Drop for TestRoot {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("failed planning fixture retained: {}", self.0.display());
            return;
        }
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("isolated planning test cleanup failed: {error}");
        }
    }
}

#[test]
#[ignore = "requires the prepared PostgreSQL Windows runtime; uses only a new isolated cluster"]
fn planning_real_storage_closes_calendar_tree_mutation_and_recovery_contracts() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime env"))
        .canonicalize()
        .expect("runtime");
    let fixture = TestRoot::new();
    let cluster = fixture.0.join("cluster");
    let credential = BootstrapCredential::from_secret("a".repeat(64)).expect("test credential");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credential)
        .expect("initialize isolated cluster");
    let mut diagnostics=planning_projection::ProjectionDiagnostics::prepare(&runtime,&cluster,&fixture.0);
    let mut manager = PostgresProcessManager::new(&runtime, &cluster, credential).expect("manager");
    manager.start().expect("start isolated PostgreSQL");
    let key = WorkspaceDatabaseKey::new("a".repeat(32)).expect("database key");
    let target = DatabaseTarget::workspace(&key);
    let scope = PlanningScope::new("workspace-a").expect("scope");
    let original;
    {
        let catalog = manager.database_catalog().expect("catalog");
        catalog.ensure_workspace_database(&key).expect("database");
        let migrations = planning_migration_set().expect("migrations");
        let v6=MigrationSet::new(migrations.module().clone(),migrations.migrations()[..6].to_vec()).expect("v6 fixture");
        assert_eq!(
            catalog
                .apply_migrations(&target, &v6)
                .expect("apply")
                .applied_versions,
            vec![1, 2, 3, 4, 5, 6]
        );
        let mut migration_probe=catalog.connect(&target).expect("v6 probe");
        let legacy=planning_projection::seed_v6_fixture(&mut migration_probe);
        migration_probe.batch_execute("UPDATE yichen_planning.items SET parent_task_id='v6-leaf' WHERE scope_id='projection-v6' AND item_id='v6-root'").expect("legacy corrupt forest");
        assert!(catalog.apply_migrations(&target,&migrations).is_err(),"cycle must stop migration, not silently disappear");
        assert!(migration_probe.query_one("SELECT to_regclass('yichen_planning.task_projection') IS NULL",&[]).expect("migration rollback").get::<_,bool>(0),"failed backfill creates no partial projection schema");
        migration_probe.batch_execute("UPDATE yichen_planning.items SET parent_task_id=NULL WHERE scope_id='projection-v6' AND item_id='v6-root'").expect("explicit fixture repair");
        planning_projection::seed_v6_depth_fixture(&mut migration_probe);
        assert!(catalog.apply_migrations(&target,&migrations).is_err(),"legacy depth 5001 must stop migration");
        migration_probe.batch_execute("DELETE FROM yichen_planning.items WHERE scope_id='projection-depth' AND item_id='depth-5001'").expect("explicit depth fixture repair");
        assert_eq!(catalog.apply_migrations(&target,&migrations).expect("v7 backfill").applied_versions,vec![7]);
        assert!(
            catalog
                .apply_migrations(&target, &migrations)
                .expect("reapply")
                .applied_versions
                .is_empty()
        );
        let service = PostgresPlanningService::new(catalog.connect(&target).expect("connect"));
        let mut probe = catalog.connect(&target).expect("probe");
        planning_projection::assert_v6_fixture(&service,&mut probe,&legacy);
        planning_projection::assert_depth_boundary(&service,&mut probe);
        let empty = service
            .inspect(
                &scope,
                PlanningInspectRequest {
                    range: range(),
                    limit: 10,
                },
            )
            .expect("empty");
        assert!(empty.calendar.items.is_empty());
        assert!(empty.tasks.items.is_empty());
        assert_eq!(empty.change_cursor, 0);
        assert_eq!(
            probe
                .query_one("SELECT count(*) FROM yichen_planning.scope_state WHERE scope_id=$1", &[&scope.workspace_id()])
                .expect("scope count")
                .get::<_, i64>(0),
            0,
            "read-only projections do not initialize ownership"
        );
        assert!(
            probe
                .query(
                    "SELECT column_name FROM information_schema.columns
            WHERE table_schema='yichen_planning' AND table_name='items'
            AND column_name IN ('plan_id','deadline_date','estimated_minutes')",
                    &[]
                )
                .expect("live schema")
                .is_empty()
        );
        assert!(
            probe
                .query_one(
                    "SELECT NOT EXISTS (SELECT 1 FROM pg_constraint
            WHERE conrelid='yichen_planning.occurrences'::regclass AND contype='c'
            AND pg_get_constraintdef(oid) LIKE '%''completed''%') AS event_only",
                    &[]
                )
                .expect("event-only occurrence schema")
                .get::<_, bool>(0)
        );

        let create = task_request("root-create", "Root", None, None);
        original = service
            .create_task(&scope, NOW, create.clone())
            .expect("create")
            .receipt;
        let replay = service
            .create_task(&scope, NOW + 1, create.clone())
            .expect("replay");
        assert!(replay.replayed);
        assert_eq!(replay.receipt, original);
        assert_eq!(
            service
                .create_task(
                    &scope,
                    NOW + 2,
                    PlanningTaskCreateRequest {
        body: String::new(),
                        title: "Different".into(),
                        ..create
                    }
                )
                .expect_err("changed replay")
                .kind(),
            PlanningErrorKind::MutationConflict
        );
        assert_eq!(
            service
                .operation(
                    &scope,
                    PlanningOperationGetRequest {
                        mutation_id: "root-create".into()
                    }
                )
                .expect("lookup")
                .receipt,
            Some(original.clone())
        );

        assert_scope_and_dates(&service, &scope, &original.item);
        assert_tree(&service, &scope, &original.item);
        assert_cursor_fences(&service, &scope);
        manual_review::assert_task_archive_contracts(&service);
        manual_review::assert_event_occurrence_archive_contracts(&service,&mut probe);
        planning_projection::assert_projection_contracts(&service,&mut probe,diagnostics.as_mut(),&mut ||catalog.connect(&target).expect("owned sample session"));
        assert_concurrent_replay_and_cas(
            catalog.connect(&target).expect("one"),
            catalog.connect(&target).expect("two"),
            &scope,
        );
    }
    manager.stop(StopReason::ApplicationShutdown).expect("stop");
    if let Some(diagnostics)=&diagnostics {diagnostics.persist();}
    manager.start().expect("restart");
    {
        let catalog = manager.database_catalog().expect("restarted catalog");
        let service = PostgresPlanningService::new(catalog.connect(&target).expect("reconnect"));
        assert_eq!(
            service
                .operation(
                    &scope,
                    PlanningOperationGetRequest {
                        mutation_id: "root-create".into()
                    }
                )
                .expect("persisted receipt")
                .receipt,
            Some(original.clone())
        );
        assert_eq!(
            service
                .create_task(
                    &scope,
                    NOW + 1000,
                    task_request("root-create", "Root", None, None)
                )
                .expect("persisted replay")
                .receipt,
            original
        );
        let read = get(&service, &scope, &original.item.item_id);
        assert!(read.item.task_has_children);
        assert!(read.task_progress.expect("persisted tree").total_leaf_tasks > 0);
        planning_projection::assert_projection_recovery(&service);
    }
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("final shutdown");
    if let Some(diagnostics)=&diagnostics {diagnostics.persist();}
}

fn range() -> PlanningDateRange {
    PlanningDateRange {
        start_date: "2026-10-01".into(),
        end_date: "2026-10-04".into(),
        time_zone: "Asia/Hong_Kong".into(),
    }
}
fn precondition(item: &PlanningItem) -> RevisionedWritePrecondition {
    RevisionedWritePrecondition {
        target_type: "planning.item".into(),
        target_id: item.item_id.clone(),
        expected_revision: item.revision,
    }
}
fn task_request(
    id: &str,
    title: &str,
    parent: Option<&str>,
    date: Option<&str>,
) -> PlanningTaskCreateRequest {
    PlanningTaskCreateRequest {
        body: String::new(),
        mutation_id: id.into(),
        title: title.into(),
        notes: String::new(),
        parent_task_id: parent.map(str::to_owned),
        task_date: date.map(str::to_owned),
    }
}
fn create_task(
    service: &PostgresPlanningService,
    scope: &PlanningScope,
    id: &str,
    parent: Option<&str>,
    date: Option<&str>,
) -> PlanningItem {
    service
        .create_task(scope, NOW, task_request(id, id, parent, date))
        .expect("create task")
        .receipt
        .item
}
fn get(
    service: &PostgresPlanningService,
    scope: &PlanningScope,
    id: &str,
) -> PlanningItemGetResult {
    service
        .get(scope, PlanningItemGetRequest { item_id: id.into() })
        .expect("get")
}
fn progress(
    service: &PostgresPlanningService,
    scope: &PlanningScope,
    id: &str,
    completed: u64,
    total: u64,
) {
    let value = get(service, scope, id).task_progress.expect("progress");
    assert_eq!(
        (value.completed_leaf_tasks, value.total_leaf_tasks),
        (completed, total)
    );
}
fn complete(
    service: &PostgresPlanningService,
    scope: &PlanningScope,
    item: &PlanningItem,
    id: &str,
    completed: bool,
) -> PlanningItem {
    let current = get(service, scope, &item.item_id).item;
    service
        .complete_task(
            scope,
            NOW + 10,
            PlanningTaskCompleteRequest {
                mutation_id: id.into(),
                precondition: precondition(&current),
                completed,
            },
        )
        .expect("toggle leaf")
        .receipt
        .item
}
fn metadata(
    item: &PlanningItem,
    id: &str,
    parent: Option<String>,
    date: Option<String>,
) -> PlanningTaskUpdateRequest {
    PlanningTaskUpdateRequest {
        body: String::new(),
        mutation_id: id.into(),
        precondition: precondition(item),
        title: item.title.clone(),
        notes: item.notes.clone(),
        parent_task_id: parent,
        task_date: date,
    }
}
fn list_request(filters: PlanningListFilters, limit: u32) -> PlanningItemsListRequest {
    PlanningItemsListRequest {
        page: PageRequest {
            cursor: None,
            limit,
        },
        filters,
    }
}

fn assert_scope_and_dates(
    service: &PostgresPlanningService,
    scope: &PlanningScope,
    root: &PlanningItem,
) {
    let other = PlanningScope::new("workspace-b").expect("other scope");
    assert_eq!(
        service
            .get(
                &other,
                PlanningItemGetRequest {
                    item_id: root.item_id.clone()
                }
            )
            .expect_err("cross scope get")
            .kind(),
        PlanningErrorKind::NotFound
    );
    assert_eq!(
        service
            .create_task(
                &other,
                NOW,
                task_request("wrong-parent", "Task", Some(&root.item_id), None)
            )
            .expect_err("cross scope parent")
            .kind(),
        PlanningErrorKind::ReferenceNotFound
    );
    assert!(
        service
            .operation(
                &other,
                PlanningOperationGetRequest {
                    mutation_id: "wrong-parent".into()
                }
            )
            .expect("no failed receipt")
            .receipt
            .is_none()
    );
    assert_eq!(
        service
            .create_task(
                scope,
                NOW,
                task_request("bad-date", "Bad", None, Some("2026-02-30"))
            )
            .expect_err("Gregorian validity")
            .kind(),
        PlanningErrorKind::InvalidRequest
    );

    let long_notes = "Detailed notes ".repeat(100);
    let event = service
        .create_event(
            scope,
            NOW,
            PlanningEventCreateRequest {
                mutation_id: "event-create".into(),
                title: "Calendar plan".into(),
                notes: long_notes.clone(),
                schedule: PlanningSchedule::AllDay {
                    start_date: "2026-10-01".into(),
                    end_date: "2026-10-03".into(),
                },
            },
        )
        .expect("event")
        .receipt
        .item;
    assert_eq!(get(service, scope, &event.item_id).item.notes, long_notes);
    let calendar = service
        .list_calendar(
            scope,
            PlanningCalendarListRequest {
                range: range(),
                page: PageRequest {
                    cursor: None,
                    limit: 100,
                },
                filters: PlanningListFilters::default(),
            },
        )
        .expect("calendar");
    assert!(
        calendar
            .items
            .iter()
            .any(|item| item.item_id == event.item_id)
    );
    assert!(
        !calendar
            .items
            .iter()
            .any(|item| item.item_id == root.item_id),
        "undated root stays outside calendar"
    );
    assert!(
        calendar
            .items
            .iter()
            .find(|item| item.item_id == event.item_id)
            .expect("summary")
            .notes_preview
            .len()
            <= 160
    );
    let boundary = service
        .list_calendar(
            scope,
            PlanningCalendarListRequest {
                range: PlanningDateRange {
                    start_date: "2026-10-03".into(),
                    end_date: "2026-10-04".into(),
                    time_zone: "Asia/Hong_Kong".into(),
                },
                page: PageRequest {
                    cursor: None,
                    limit: 100,
                },
                filters: PlanningListFilters::default(),
            },
        )
        .expect("boundary");
    assert!(
        !boundary
            .items
            .iter()
            .any(|item| item.item_id == event.item_id),
        "end is exclusive"
    );
    assert_eq!(
        service
            .create_task(
                scope,
                NOW,
                task_request("event-parent", "Child", Some(&event.item_id), None)
            )
            .expect_err("event cannot parent task")
            .kind(),
        PlanningErrorKind::ReferenceNotFound
    );
    let moved = service
        .update_event(
            scope,
            NOW + 1,
            PlanningEventUpdateRequest {
                mutation_id: "event-move".into(),
                precondition: precondition(&event),
                title: event.title.clone(),
                notes: event.notes.clone(),
                schedule: PlanningSchedule::AllDay {
                    start_date: "2026-10-04".into(),
                    end_date: "2026-10-05".into(),
                },
            },
        )
        .expect("same fact edited")
        .receipt
        .item;
    assert_eq!(get(service, scope, &moved.item_id).item.notes, long_notes);
}

fn assert_tree(service: &PostgresPlanningService, scope: &PlanningScope, root: &PlanningItem) {
    let a = create_task(service, scope, "A", Some(&root.item_id), Some("2026-10-01"));
    let group = create_task(service, scope, "nested-A", Some(&a.item_id), None);
    let a1 = create_task(
        service,
        scope,
        "A1",
        Some(&group.item_id),
        Some("2026-10-02"),
    );
    let a2 = create_task(service, scope, "A2", Some(&group.item_id), None);
    let a3 = create_task(service, scope, "A3", Some(&group.item_id), None);
    let b = create_task(service, scope, "B", Some(&root.item_id), Some("2026-10-02"));
    complete(service, scope, &a1, "A1-done", true);
    complete(service, scope, &a2, "A2-done", true);
    complete(service, scope, &b, "B-done", true);
    progress(service, scope, &root.item_id, 3, 4);
    progress(service, scope, &a.item_id, 2, 3);
    assert_eq!(
        get(service, scope, &root.item_id).item.task_status,
        Some(PlanningTaskStatus::InProgress)
    );
    let root_now = get(service, scope, &root.item_id).item;
    for completed in [true, false] {
        assert_eq!(
            service
                .complete_task(
                    scope,
                    NOW + 11,
                    PlanningTaskCompleteRequest {
                        mutation_id: format!("parent-toggle-{completed}"),
                        precondition: precondition(&root_now),
                        completed,
                    }
                )
                .expect_err("parents have no completion override")
                .kind(),
            PlanningErrorKind::StateConflict
        );
    }
    assert_eq!(
        service
            .update_task(
                scope,
                NOW + 11,
                metadata(&root_now, "self-parent", Some(root.item_id.clone()), None)
            )
            .expect_err("self parent")
            .kind(),
        PlanningErrorKind::InvalidRequest
    );
    assert_eq!(
        service
            .update_task(
                scope,
                NOW + 11,
                metadata(&root_now, "cycle", Some(a1.item_id.clone()), None)
            )
            .expect_err("descendant parent")
            .kind(),
        PlanningErrorKind::InvalidRequest
    );
    let children = service
        .list_items(
            scope,
            list_request(
                PlanningListFilters {
                    kinds: vec![PlanningItemKind::Task],
                    parent_task_id: Some(group.item_id.clone()),
                    ..Default::default()
                },
                1,
            ),
        )
        .expect("paged children");
    assert_eq!(children.items.len(), 1);
    assert!(children.next_cursor.is_some());
    progress(service, scope, &root.item_id, 3, 4);
    let roots = service
        .list_items(
            scope,
            list_request(
                PlanningListFilters {
                    kinds: vec![PlanningItemKind::Task],
                    roots_only: true,
                    task_statuses: vec![PlanningTaskStatus::InProgress],
                    ..Default::default()
                },
                100,
            ),
        )
        .expect("derived status filtering");
    let metric = roots
        .task_progress
        .iter()
        .find(|value| value.task_id == root.item_id)
        .expect("root metric");
    assert_eq!(
        (metric.completed_leaf_tasks, metric.total_leaf_tasks),
        (3, 4)
    );

    let a3_archived = service
        .archive(
            scope,
            NOW + 12,
            PlanningArchiveRequest {
                mutation_id: "archive-A3".into(),
                precondition: precondition(&a3),
            },
        )
        .expect("archive child")
        .receipt
        .item;
    progress(service, scope, &root.item_id, 3, 3);
    assert_eq!(
        get(service, scope, &root.item_id).item.task_status,
        Some(PlanningTaskStatus::Completed)
    );
    let a_archived = service
        .archive(
            scope,
            NOW + 13,
            PlanningArchiveRequest {
                mutation_id: "archive-A".into(),
                precondition: precondition(&a),
            },
        )
        .expect("archive branch")
        .receipt
        .item;
    let a1_hidden = get(service, scope, &a1.item_id).item;
    assert!(a1_hidden.effectively_archived);
    assert!(
        a1_hidden.archived_at_unix_ms.is_none(),
        "children keep their own facts"
    );
    progress(service, scope, &root.item_id, 1, 1);
    assert_eq!(
        service
            .update_task(
                scope,
                NOW + 14,
                metadata(
                    &a1_hidden,
                    "hidden-edit",
                    a1_hidden.parent_task_id.clone(),
                    None
                )
            )
            .expect_err("hidden descendants are read-only")
            .kind(),
        PlanningErrorKind::ItemArchived
    );
    assert_eq!(
        service
            .restore(
                scope,
                NOW + 14,
                PlanningRestoreRequest {
                    mutation_id: "hidden-restore".into(),
                    precondition: precondition(&a3_archived),
                }
            )
            .expect_err("restore ancestor first")
            .kind(),
        PlanningErrorKind::ReferenceArchived
    );
    let calendar = service
        .list_calendar(
            scope,
            PlanningCalendarListRequest {
                range: range(),
                page: PageRequest {
                    cursor: None,
                    limit: 100,
                },
                filters: Default::default(),
            },
        )
        .expect("hidden calendar");
    assert!(!calendar.items.iter().any(|item| item.item_id == a1.item_id));
    service
        .restore(
            scope,
            NOW + 15,
            PlanningRestoreRequest {
                mutation_id: "restore-A".into(),
                precondition: precondition(&a_archived),
            },
        )
        .expect("restore branch");
    assert!(!get(service, scope, &a1.item_id).item.effectively_archived);
    assert!(
        get(service, scope, &a3.item_id)
            .item
            .archived_at_unix_ms
            .is_some()
    );
    progress(service, scope, &root.item_id, 3, 3);
    service
        .restore(
            scope,
            NOW + 16,
            PlanningRestoreRequest {
                mutation_id: "restore-A3".into(),
                precondition: precondition(&a3_archived),
            },
        )
        .expect("restore explicit child");
    progress(service, scope, &root.item_id, 3, 4);

    let b_now = get(service, scope, &b.item_id).item;
    let b_moved = service
        .update_task(
            scope,
            NOW + 17,
            metadata(&b_now, "B-root", None, Some("2026-10-03".into())),
        )
        .expect("move subtree to independent root")
        .receipt
        .item;
    progress(service, scope, &root.item_id, 2, 3);
    progress(service, scope, &b.item_id, 1, 1);
    let b_back = service
        .update_task(
            scope,
            NOW + 18,
            metadata(
                &b_moved,
                "B-back",
                Some(root.item_id.clone()),
                b_moved.task_date.clone(),
            ),
        )
        .expect("reparent")
        .receipt
        .item;
    assert_eq!(b_back.task_date.as_deref(), Some("2026-10-03"));
    assert!(
        get(service, scope, &root.item_id).item.task_date.is_none(),
        "no inherited date duplication"
    );
    progress(service, scope, &root.item_id, 3, 4);
    complete(service, scope, &a1, "A1-undone", false);
    progress(service, scope, &root.item_id, 2, 4);
    complete(service, scope, &a1, "A1-redone", true);

    let mut deep_parent = root.item_id.clone();
    for level in 0..128 {
        deep_parent = create_task(
            service,
            scope,
            &format!("deep-{level}"),
            Some(&deep_parent),
            None,
        )
        .item_id;
    }
    progress(service, scope, &root.item_id, 3, 5);
    let deep_leaf = get(service, scope, &deep_parent).item;
    complete(service, scope, &deep_leaf, "deep-done", true);
    progress(service, scope, &root.item_id, 4, 5);

    let only_parent = create_task(service, scope, "only-parent", None, None);
    let only_leaf = create_task(
        service,
        scope,
        "only-leaf",
        Some(&only_parent.item_id),
        None,
    );
    service
        .archive(
            scope,
            NOW + 20,
            PlanningArchiveRequest {
                mutation_id: "archive-only-leaf".into(),
                precondition: precondition(&only_leaf),
            },
        )
        .expect("archive final active leaf");
    let structural_parent = get(service, scope, &only_parent.item_id);
    assert!(structural_parent.item.task_has_children);
    progress(service, scope, &only_parent.item_id, 0, 0);
    assert_eq!(
        service
            .complete_task(
                scope,
                NOW + 21,
                PlanningTaskCompleteRequest {
                    mutation_id: "empty-parent-complete".into(),
                    precondition: precondition(&structural_parent.item),
                    completed: true,
                }
            )
            .expect_err("archived children do not turn parent into a base task")
            .kind(),
        PlanningErrorKind::StateConflict
    );
}

fn assert_cursor_fences(service: &PostgresPlanningService, scope: &PlanningScope) {
    let query = list_request(
        PlanningListFilters {
            kinds: vec![PlanningItemKind::Task],
            roots_only: true,
            ..Default::default()
        },
        1,
    );
    let first = service
        .list_items(scope, query.clone())
        .expect("first page");
    let cursor = first.next_cursor.expect("more roots");
    let next = PlanningItemsListRequest {
        page: PageRequest {
            cursor: Some(cursor),
            limit: 1,
        },
        ..query
    };
    assert!(
        !service
            .list_items(scope, next.clone())
            .expect("second page")
            .items
            .is_empty()
    );
    let other = PlanningScope::new("workspace-b").expect("other");
    assert_eq!(
        service
            .list_items(&other, next.clone())
            .expect_err("scope-bound cursor")
            .kind(),
        PlanningErrorKind::InvalidRequest
    );
    create_task(service, scope, "cursor-expiry", None, None);
    assert_eq!(
        service
            .list_items(scope, next)
            .expect_err("revision-bound cursor")
            .kind(),
        PlanningErrorKind::CursorExpired
    );
}

fn assert_concurrent_replay_and_cas(one: Client, two: Client, scope: &PlanningScope) {
    let scope = scope.clone();
    let services = [
        PostgresPlanningService::new(one),
        PostgresPlanningService::new(two),
    ];
    let barrier = Arc::new(Barrier::new(2));
    let outputs = std::thread::scope(|threads| {
        let handles = services
            .iter()
            .map(|service| {
                let barrier = Arc::clone(&barrier);
                let scope = &scope;
                threads.spawn(move || {
                    barrier.wait();
                    service
                        .create_task(
                            scope,
                            NOW,
                            task_request("concurrent-create", "Concurrent", None, None),
                        )
                        .expect("concurrent replay")
                })
            })
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("worker"))
            .collect::<Vec<_>>()
    });
    assert_eq!(outputs[0].receipt, outputs[1].receipt);
    assert_ne!(outputs[0].replayed, outputs[1].replayed);
    let item = outputs[0].receipt.item.clone();
    let barrier = Arc::new(Barrier::new(2));
    let outputs = std::thread::scope(|threads| {
        let handles = services
            .iter()
            .enumerate()
            .map(|(index, service)| {
                let barrier = Arc::clone(&barrier);
                let item = &item;
                let scope = &scope;
                threads.spawn(move || {
                    barrier.wait();
                    service.update_task(
                        scope,
                        NOW + 1,
                        metadata(
                            item,
                            &format!("concurrent-update-{index}"),
                            None,
                            Some("2026-10-02".into()),
                        ),
                    )
                })
            })
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("worker"))
            .collect::<Vec<_>>()
    });
    assert_eq!(outputs.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(
        outputs
            .iter()
            .filter_map(|result| result.as_ref().err())
            .next()
            .expect("one conflict")
            .kind(),
        PlanningErrorKind::RevisionConflict
    );
}
