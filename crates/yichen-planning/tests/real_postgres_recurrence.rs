use std::fs;
use std::path::PathBuf;

use chrono::DateTime;
use uuid::Uuid;
use yichen_contracts::*;
use yichen_planning::{
    PlanningErrorKind, PlanningScope, PostgresPlanningService, planning_migration_set,
    preview_recurrence,
};
use yichen_postgres_runtime::{
    BootstrapCredential, DatabaseTarget, PostgresClusterInitializer, PostgresProcessManager,
    WorkspaceDatabaseKey,
};
use yichen_runtime::StopReason;

struct IsolatedRoot(PathBuf);
impl IsolatedRoot {
    fn new() -> Self {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../var/test/planning-recurrence-postgres");
        fs::create_dir_all(&base).expect("test base");
        let base = base.canonicalize().expect("canonical base");
        let root = base.join(Uuid::new_v4().simple().to_string());
        fs::create_dir(&root).expect("isolated root");
        let root = root.canonicalize().expect("canonical root");
        assert!(root.starts_with(&base));
        Self(root)
    }
}
impl Drop for IsolatedRoot {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("isolated recurrence cleanup: {error}");
        }
    }
}

fn instant(value: &str) -> i64 {
    DateTime::parse_from_rfc3339(value)
        .expect("instant")
        .timestamp_millis()
}
fn now(value: &str) -> u64 {
    u64::try_from(instant(value)).expect("current timestamp")
}
fn day(date: &str, end: &str) -> PlanningSchedule {
    PlanningSchedule::AllDay {
        start_date: date.into(),
        end_date: end.into(),
    }
}
fn range(start: &str, end: &str) -> PlanningDateRange {
    PlanningDateRange {
        start_date: start.into(),
        end_date: end.into(),
        time_zone: "Etc/UTC".into(),
    }
}
fn rule(frequency: PlanningRepeatFrequency, count: Option<u32>) -> PlanningRecurrenceRule {
    PlanningRecurrenceRule::Interval {
        frequency,
        interval: 1,
        weekdays: vec![],
        month_days: vec![],
        count,
        until_date: None,
    }
}
fn precondition(item: &PlanningItem) -> RevisionedWritePrecondition {
    RevisionedWritePrecondition {
        target_type: "planning.item".into(),
        target_id: item.item_id.clone(),
        expected_revision: item.revision,
    }
}
fn event(id: &str, schedule: PlanningSchedule) -> PlanningEventCreateRequest {
    PlanningEventCreateRequest {
        mutation_id: id.into(),
        title: "Event".into(),
        notes: "full notes".into(),
        schedule,
    }
}
fn list(
    service: &PostgresPlanningService,
    scope: &PlanningScope,
    item_id: &str,
) -> PlanningRecurrenceListResult {
    service
        .list_recurrences(
            scope,
            PlanningRecurrenceListRequest {
        archive: PlanningArchiveFilter::Active,
                range: range("2026-10-01", "2026-10-22"),
                limit: 100,
                item_id: Some(item_id.into()),
            },
        )
        .expect("occurrences")
}
fn change(
    id: &str,
    value: &PlanningOccurrence,
    action: PlanningOccurrenceAction,
    schedule: Option<PlanningSchedule>,
) -> PlanningOccurrenceChangeRequest {
    PlanningOccurrenceChangeRequest {
        mutation_id: id.into(),
        series_id: value.series_id.clone(),
        occurrence_id: value.occurrence_id.clone(),
        expected_revision: value.revision,
        action,
        original_schedule: value.original_schedule.clone(),
        schedule,
    }
}
fn occurrence(result: PlanningScheduleMutationResult) -> PlanningOccurrence {
    match result.receipt.result {
        PlanningScheduleOperationValue::Occurrence { occurrence } => occurrence,
        _ => panic!("occurrence result"),
    }
}
fn series(result: PlanningScheduleMutationResult) -> PlanningRecurrenceSeries {
    match result.receipt.result {
        PlanningScheduleOperationValue::Series { series } => series,
        _ => panic!("series result"),
    }
}

#[test]
#[ignore = "requires prepared PostgreSQL runtime; uses a fresh isolated cluster only"]
fn recurrence_history_and_millisecond_occurrences_survive_restart() {
    let runtime = PathBuf::from(std::env::var_os("YICHEN_POSTGRES_RUNTIME").expect("runtime"))
        .canonicalize()
        .expect("runtime path");
    let fixture = IsolatedRoot::new();
    let cluster = fixture.0.join("cluster");
    let credentials = BootstrapCredential::from_secret("b".repeat(64)).expect("credentials");
    PostgresClusterInitializer::new(&runtime, &cluster)
        .expect("initializer")
        .initialize(&credentials)
        .expect("initialize");
    let mut manager =
        PostgresProcessManager::new(&runtime, &cluster, credentials).expect("manager");
    manager.start().expect("start");
    let scope = PlanningScope::new("recurrence-personal").expect("scope");
    let key = WorkspaceDatabaseKey::new("b".repeat(32)).expect("key");
    let target = DatabaseTarget::workspace(&key);
    let remembered_occurrence;
    {
        let catalog = manager.database_catalog().expect("catalog");
        catalog.ensure_workspace_database(&key).expect("database");
        let migrations = planning_migration_set().expect("migration set");
        assert_eq!(
            catalog
                .apply_migrations(&target, &migrations)
                .expect("migrate")
                .applied_versions,
            vec![1, 2, 3, 4, 5, 6, 7]
        );
        assert!(
            catalog
                .apply_migrations(&target, &migrations)
                .expect("repeat migration")
                .applied_versions
                .is_empty()
        );
        let mut connection = catalog.connect(&target).expect("connect");
        let schema = connection
            .query_one(
                "SELECT to_regclass('yichen_planning.reminders') IS NULL
                    AND to_regclass('yichen_planning.reminder_notifications') IS NULL
                    AND to_regclass('yichen_planning.reminder_runtime_state') IS NULL AS removed,
                    to_regclass('yichen_planning.recurrence_series') IS NOT NULL AS recurrence_kept",
                &[],
            )
            .expect("notification schema removal");
        assert!(schema.get::<_, bool>("removed"));
        assert!(schema.get::<_, bool>("recurrence_kept"));
        let service = PostgresPlanningService::new(connection);
        let base = now("2026-10-01T00:00:00Z");
        let item = service
            .create_event(
                &scope,
                base,
                event("repeat-event", day("2026-10-01", "2026-10-02")),
            )
            .expect("event")
            .receipt
            .item;
        let set = PlanningRecurrenceSetRequest {
            mutation_id: "repeat-set".into(),
            item_id: item.item_id.clone(),
            expected_series_revision: None,
            rule: rule(PlanningRepeatFrequency::Weekly, Some(3)),
            anchor_schedule: item.schedule.clone().expect("schedule"),
            time_zone: "Etc/UTC".into(),
        };
        let created = service
            .set_recurrence(&scope, base, set.clone())
            .expect("set");
        assert!(
            service
                .set_recurrence(&scope, base + 1, set.clone())
                .expect("replay")
                .replayed
        );
        let mut mismatch = set.clone();
        mismatch.rule = rule(PlanningRepeatFrequency::Daily, Some(3));
        assert_eq!(
            service
                .set_recurrence(&scope, base + 2, mismatch)
                .expect_err("changed replay")
                .kind(),
            PlanningErrorKind::MutationConflict
        );
        let active = series(created);
        let initial = list(&service, &scope, &item.item_id);
        assert_eq!(initial.occurrences.len(), 3);
        assert!(initial.occurrences.iter().all(|value| value.revision == 0));
        let first = &initial.occurrences[0];
        let done = occurrence(
            service
                .change_occurrence(
                    &scope,
                    base + 3,
                    change("occ-done", first, PlanningOccurrenceAction::Skip, None),
                )
                .expect("skip one"),
        );
        assert_eq!(done.status, PlanningOccurrenceStatus::Skipped);
        assert_eq!(
            list(&service, &scope, &item.item_id).occurrences[2].status,
            PlanningOccurrenceStatus::Pending
        );
        assert_eq!(
            service
                .complete_task(
                    &scope,
                    base + 4,
                    PlanningTaskCompleteRequest {
                        mutation_id: "not-entire-series".into(),
                        precondition: precondition(&item),
                        completed: true,
                    }
                )
                .expect_err("not group completion")
                .kind(),
            PlanningErrorKind::ItemKindMismatch
        );
        assert_eq!(
            service
                .change_occurrence(
                    &scope,
                    base + 4,
                    change("stale-occ", first, PlanningOccurrenceAction::Skip, None)
                )
                .expect_err("stale")
                .kind(),
            PlanningErrorKind::RevisionConflict
        );
        let reopened = occurrence(
            service
                .change_occurrence(
                    &scope,
                    base + 5,
                    change("occ-reopen", &done, PlanningOccurrenceAction::Reopen, None),
                )
                .expect("reopen"),
        );
        let moved = occurrence(
            service
                .change_occurrence(
                    &scope,
                    base + 6,
                    change(
                        "occ-move",
                        &reopened,
                        PlanningOccurrenceAction::Reschedule,
                        Some(day("2026-10-02", "2026-10-03")),
                    ),
                )
                .expect("reschedule only this"),
        );
        assert_eq!(moved.occurrence_id, first.occurrence_id);
        assert_eq!(
            list(&service, &scope, &item.item_id).occurrences[0].schedule,
            moved.schedule
        );
        let october_first = service
            .list_recurrences(
                &scope,
                PlanningRecurrenceListRequest {
        archive: PlanningArchiveFilter::Active,
                    range: range("2026-10-01", "2026-10-02"),
                    limit: 100,
                    item_id: Some(item.item_id.clone()),
                },
            )
            .expect("moved out");
        assert!(october_first.occurrences.is_empty());
        let skipped = occurrence(
            service
                .change_occurrence(
                    &scope,
                    base + 7,
                    change(
                        "occ-skip",
                        &initial.occurrences[1],
                        PlanningOccurrenceAction::Skip,
                        None,
                    ),
                )
                .expect("skip one"),
        );
        assert_eq!(skipped.status, PlanningOccurrenceStatus::Skipped);
        let paused = series(
            service
                .change_recurrence_state(
                    &scope,
                    now("2026-10-03T00:00:00Z"),
                    PlanningRecurrenceStateRequest {
                        mutation_id: "series-pause".into(),
                        series_id: active.series_id.clone(),
                        expected_revision: active.revision,
                        state: PlanningRecurrenceState::Paused,
                    },
                )
                .expect("pause"),
        );
        let paused_list = list(&service, &scope, &item.item_id);
        assert_eq!(paused_list.series[0].state, PlanningRecurrenceState::Paused);
        assert_eq!(
            paused_list.occurrences.len(),
            2,
            "preserve materialized history, omit future untouched dates"
        );
        let resumed = series(
            service
                .change_recurrence_state(
                    &scope,
                    now("2026-10-10T00:00:00Z"),
                    PlanningRecurrenceStateRequest {
                        mutation_id: "series-resume".into(),
                        series_id: paused.series_id.clone(),
                        expected_revision: paused.revision,
                        state: PlanningRecurrenceState::Active,
                    },
                )
                .expect("resume"),
        );
        assert_eq!(list(&service, &scope, &item.item_id).occurrences.len(), 3);
        let revised = series(
            service
                .set_recurrence(
                    &scope,
                    now("2026-10-10T01:00:00Z"),
                    PlanningRecurrenceSetRequest {
                        mutation_id: "series-future".into(),
                        item_id: item.item_id.clone(),
                        expected_series_revision: Some(resumed.revision),
                        rule: rule(PlanningRepeatFrequency::Daily, Some(2)),
                        anchor_schedule: day("2026-10-12", "2026-10-13"),
                        time_zone: "Etc/UTC".into(),
                    },
                )
                .expect("future rewrite"),
        );
        let revised_list = list(&service, &scope, &item.item_id);
        assert_eq!(revised_list.occurrences.len(), 4);
        assert!(
            revised_list
                .occurrences
                .iter()
                .any(|value| value.occurrence_id == moved.occurrence_id)
        );
        let stopped = series(
            service
                .change_recurrence_state(
                    &scope,
                    now("2026-10-12T12:00:00Z"),
                    PlanningRecurrenceStateRequest {
                        mutation_id: "series-stop".into(),
                        series_id: revised.series_id.clone(),
                        expected_revision: revised.revision,
                        state: PlanningRecurrenceState::Stopped,
                    },
                )
                .expect("stop"),
        );
        assert_eq!(list(&service, &scope, &item.item_id).occurrences.len(), 3);
        assert_eq!(
            service
                .change_recurrence_state(
                    &scope,
                    now("2026-10-12T13:00:00Z"),
                    PlanningRecurrenceStateRequest {
                        mutation_id: "no-resume-stopped".into(),
                        series_id: stopped.series_id.clone(),
                        expected_revision: stopped.revision,
                        state: PlanningRecurrenceState::Active
                    }
                )
                .expect_err("stop final")
                .kind(),
            PlanningErrorKind::StateConflict
        );
        remembered_occurrence = moved.occurrence_id;
        elapsed_subsecond_occurrence_boundaries(&service);
        closed_segments_keep_multi_day_occupancy(&service);
        recurrence_source_pages_find_late_series_and_moved_overrides(
            &service, &mut catalog.connect(&target).expect("fixture writer"),
        );
        let foreign = PlanningScope::new("foreign").expect("scope");
        assert!(list(&service, &foreign, &item.item_id).series.is_empty());
        assert!(
            service
                .schedule_operation(
                    &foreign,
                    PlanningOperationGetRequest {
                        mutation_id: "repeat-set".into()
                    }
                )
                .expect("isolated receipt")
                .receipt
                .is_none()
        );
    }
    manager.stop(StopReason::ApplicationShutdown).expect("stop");
    manager.start().expect("restart actual process");
    {
        let catalog = manager.database_catalog().expect("restart catalog");
        let service = PostgresPlanningService::new(catalog.connect(&target).expect("reconnect"));
        let receipt = service
            .schedule_operation(
                &scope,
                PlanningOperationGetRequest {
                    mutation_id: "occ-move".into(),
                },
            )
            .expect("durable operation")
            .receipt
            .expect("receipt");
        match receipt.result {
            PlanningScheduleOperationValue::Occurrence { occurrence } => {
                assert_eq!(occurrence.occurrence_id, remembered_occurrence)
            }
            _ => panic!("occurrence receipt"),
        }
    }
    manager
        .stop(StopReason::ApplicationShutdown)
        .expect("shutdown isolated process");
}

fn recurrence_source_pages_find_late_series_and_moved_overrides(
    service: &PostgresPlanningService,
    fixture_writer: &mut postgres::Client,
) {
    let scope = PlanningScope::new("recurrence-many-sources").expect("scope");
    let created_at = now("2026-08-01T00:00:00Z");
    let late_schedule = day("2026-10-11", "2026-10-12");
    let late = service.create_event(&scope, created_at, event("late-event", late_schedule.clone()))
        .expect("late item").receipt.item;
    let late_series = series(service.set_recurrence(&scope, created_at, PlanningRecurrenceSetRequest {
        mutation_id: "late-series".into(), item_id: late.item_id.clone(), expected_series_revision: None,
        rule: rule(PlanningRepeatFrequency::Daily, Some(2)), anchor_schedule: late_schedule,
        time_zone: "Etc/UTC".into(),
    }).expect("late series"));
    let early_start = instant("2026-09-01T00:00:00Z");
    let early_anchor = serde_json::to_value(day("2026-09-01", "2026-09-02")).expect("anchor");
    let early_rule = serde_json::to_value(rule(PlanningRepeatFrequency::Daily, Some(1))).expect("rule");
    let seed = |client: &mut postgres::Client, first: i32, last: i32| {
        let id = scope.workspace_id();
        let stamp = created_at as i64;
        let mut tx = client.transaction().expect("seed transaction");
        tx.execute("INSERT INTO yichen_planning.items(scope_id,item_id,kind,title,notes,schedule,
                     created_at_unix_ms,updated_at_unix_ms,revision,schedule_start_date,schedule_end_date,
                     sort_value,body)
                    SELECT $1,'bulk-item-'||n,'event','Earlier finite series','',$2,$3,$3,1,
                     '2026-09-01','2026-09-02',$4,'' FROM generate_series($5::int,$6::int) AS n",
            &[&id, &early_anchor, &stamp, &early_start, &first, &last]).expect("seed earlier items");
        tx.execute("INSERT INTO yichen_planning.recurrence_series(scope_id,series_id,item_id,state,revision,payload)
                    SELECT $1,'bulk-series-'||n,'bulk-item-'||n,'active',1,
                     jsonb_build_object('series_id','bulk-series-'||n,'item_id','bulk-item-'||n,
                     'state','active','revision',1,'time_zone','Etc/UTC','anchor_schedule',$2::jsonb,
                     'rule',$3::jsonb,'created_at_unix_ms',$4::bigint,'updated_at_unix_ms',$4::bigint)
                    FROM generate_series($5::int,$6::int) AS n",
            &[&id, &early_anchor, &early_rule, &stamp, &first, &last]).expect("seed earlier series");
        tx.execute("INSERT INTO yichen_planning.recurrence_segments(scope_id,series_id,segment_id,effective_from_ms,payload)
                    SELECT $1,'bulk-series-'||n,1,$2,jsonb_build_object('time_zone','Etc/UTC',
                     'anchor_schedule',$3::jsonb,'rule',$4::jsonb) FROM generate_series($5::int,$6::int) AS n",
            &[&id, &early_start, &early_anchor, &early_rule, &first, &last]).expect("seed earlier segments");
        tx.commit().expect("commit isolated recurrence sources");
    };
    seed(fixture_writer, 1, 1000);
    let request = |start, end, limit, item_id| PlanningRecurrenceListRequest {
        range: range(start,end), limit, item_id, archive: PlanningArchiveFilter::Active,
    };
    let listed = service.list_recurrences(&scope, request("2026-10-11", "2026-10-13", 2, None))
        .expect("read across more than one thousand sources");
    assert_eq!(listed.occurrences.len(), 2, "the last source must not disappear behind 1000 earlier source IDs");
    assert!(listed.occurrences.iter().all(|value| value.series_id == late_series.series_id));
    assert_ne!(listed.occurrences[0].occurrence_id, listed.occurrences[1].occurrence_id);
    assert!(!listed.has_more);
    let first = service.list_recurrences(&scope, request("2026-10-11", "2026-10-13", 1, None))
        .expect("smaller result limit");
    assert_eq!(first.occurrences.as_slice(), &listed.occurrences[..1]);
    assert!(first.has_more);

    let old = &listed.occurrences[1];
    let moved = occurrence(service.change_occurrence(&scope, created_at + 1,
        change("move-only-this", old, PlanningOccurrenceAction::Reschedule,
            Some(day("2026-08-29", "2026-08-30"))))
        .expect("move before every segment's effective start"));
    let stale_drop = service.change_occurrence(&scope, created_at + 2,
        change("stale-calendar-drop", old, PlanningOccurrenceAction::Reschedule,
            Some(day("2026-10-15", "2026-10-16"))))
        .expect_err("an intervening occurrence write also fences the native drag CAS");
    assert_eq!(stale_drop.kind(), PlanningErrorKind::RevisionConflict);
    assert_eq!(stale_drop.current_revision(), Some(moved.revision));
    assert!(service.schedule_operation(&scope, PlanningOperationGetRequest {
        mutation_id: "stale-calendar-drop".into(),
    }).expect("lookup the rejected drag").receipt.is_none());
    let moved_window = service.list_recurrences(&scope, request("2026-08-29", "2026-08-30", 2, None))
        .expect("moved exception without an overlapping segment or base item");
    assert_eq!(moved_window.occurrences, vec![moved]);
    assert_eq!(moved_window.series, vec![late_series]);
    assert!(!moved_window.has_more);

    seed(fixture_writer, 1001, 4097);
    let over_budget = service.list_recurrences(&scope, request("2026-09-01", "2026-09-02", 2, None))
        .expect_err("more than the bounded candidate budget is explicitly incomplete");
    assert_eq!(over_budget.kind(), PlanningErrorKind::RecurrenceWindowIncomplete);
    assert_eq!(over_budget.code(), "planning.recurrence_window_incomplete");
    let targeted = service.list_recurrences(&scope, request("2026-10-11", "2026-10-13", 2, Some(late.item_id)))
        .expect("one item unaffected by workspace backlog");
    assert_eq!(targeted.occurrences.as_slice(), &listed.occurrences[..1]);
    assert!(!targeted.has_more);

    let template = service.create_event(&scope, created_at, event("template-event", day("2026-08-25", "2026-08-26")))
        .expect("base item within the calendar range").receipt.item;
    let template_series = series(service.set_recurrence(&scope, created_at, PlanningRecurrenceSetRequest {
        mutation_id: "template-series".into(), item_id: template.item_id, expected_series_revision: None,
        rule: rule(PlanningRepeatFrequency::Daily, Some(1)), anchor_schedule: day("2026-11-01", "2026-11-02"),
        time_zone: "Etc/UTC".into(),
    }).expect("rule entirely outside base item's window"));
    let projection = service.list_recurrences(&scope, request("2026-08-25", "2026-08-26", 2, None))
        .expect("classify the base item without generating a fake occurrence");
    assert_eq!(projection.series, vec![template_series]);
    assert!(projection.occurrences.is_empty());
    assert!(!projection.has_more);
}

fn closed_segments_keep_multi_day_occupancy(service: &PostgresPlanningService) {
    for (name, schedule, state) in [
        (
            "all-day",
            day("2026-10-02", "2026-10-05"),
            PlanningRecurrenceState::Paused,
        ),
        (
            "timed",
            PlanningSchedule::Timed {
                start_unix_ms: instant("2026-10-02T00:00:00Z"),
                end_unix_ms: instant("2026-10-05T00:00:00Z"),
                time_zone: "Etc/UTC".into(),
            },
            PlanningRecurrenceState::Stopped,
        ),
    ] {
        let scope = PlanningScope::new(format!("recurrence-occupancy-{name}")).expect("scope");
        let created_at = now("2026-10-01T00:00:00Z");
        let item = service
            .create_event(&scope, created_at, event("multi-day-event", schedule.clone()))
            .expect("multi-day event")
            .receipt
            .item;
        let active = series(
            service
                .set_recurrence(
                    &scope,
                    created_at + 1,
                    PlanningRecurrenceSetRequest {
                        mutation_id: "multi-day-series".into(),
                        item_id: item.item_id.clone(),
                        expected_series_revision: None,
                        rule: rule(PlanningRepeatFrequency::Weekly, None),
                        anchor_schedule: schedule,
                        time_zone: "Etc/UTC".into(),
                    },
                )
                .expect("weekly series"),
        );
        service
            .change_recurrence_state(
                &scope,
                now("2026-10-10T12:00:00Z"),
                PlanningRecurrenceStateRequest {
                    mutation_id: "close-multi-day-segment".into(),
                    series_id: active.series_id,
                    expected_revision: active.revision,
                    state,
                },
            )
            .expect("close while second occurrence is in progress");
        let occurrences = |start, end| {
            service
                .list_recurrences(
                    &scope,
                    PlanningRecurrenceListRequest {
                        archive: PlanningArchiveFilter::All,
                        range: range(start, end),
                        limit: 20,
                        item_id: Some(item.item_id.clone()),
                    },
                )
                .expect("list occurrences")
                .occurrences
        };
        let wide = occurrences("2026-10-09", "2026-10-23");
        let narrow = occurrences("2026-10-11", "2026-10-12");
        assert_eq!(wide.len(), 1, "future starts omitted");
        assert_eq!(wide[0].revision, 0, "no materialized override");
        assert_eq!(narrow.len(), 1);
        assert_eq!(narrow[0].occurrence_id, wide[0].occurrence_id);
        assert!(occurrences("2026-10-12", "2026-10-13").is_empty());
    }
}

fn elapsed_subsecond_occurrence_boundaries(service: &PostgresPlanningService) {
    for (name, frequency, step) in [
        ("minutely", PlanningRepeatFrequency::Minutely, 60_000),
        ("hourly", PlanningRepeatFrequency::Hourly, 3_600_000),
    ] {
        let scope = PlanningScope::new(format!("elapsed-occurrence-{name}"))
            .expect("isolated elapsed recurrence scope");
        let anchor = instant("2096-02-01T12:00:00.692Z");
        let base = u64::try_from(anchor - 15_000).expect("created timestamp");
        let schedule = PlanningSchedule::Timed {
            start_unix_ms: anchor,
            end_unix_ms: anchor + 1_000,
            time_zone: "Etc/UTC".into(),
        };
        let item = service
            .create_event(&scope, base, event("elapsed-event", schedule.clone()))
            .expect("elapsed event")
            .receipt
            .item;
        let repeat = rule(frequency, Some(2));
        service
            .set_recurrence(
                &scope,
                base + 1,
                PlanningRecurrenceSetRequest {
                    mutation_id: "elapsed-series".into(),
                    item_id: item.item_id.clone(),
                    expected_series_revision: None,
                    rule: repeat.clone(),
                    anchor_schedule: schedule.clone(),
                    time_zone: "Etc/UTC".into(),
                },
            )
            .expect("elapsed series");
        let preview = preview_recurrence(PlanningRecurrencePreviewRequest {
            rule: repeat,
            anchor_schedule: schedule.clone(),
            time_zone: "Etc/UTC".into(),
            range: range("2096-02-01", "2096-02-02"),
            limit: 10,
        })
        .expect("elapsed preview");
        let listed = service
            .list_recurrences(
                &scope,
                PlanningRecurrenceListRequest {
        archive: PlanningArchiveFilter::Active,
                    range: range("2096-02-01", "2096-02-02"),
                    limit: 10,
                    item_id: Some(item.item_id.clone()),
                },
            )
            .expect("elapsed list");
        assert_eq!(preview.schedules.len(), 2);
        assert_eq!(preview.schedules[0], schedule);
        assert_eq!(listed.occurrences.len(), 2);
        for (index, (preview, listed)) in
            preview.schedules.iter().zip(&listed.occurrences).enumerate()
        {
            assert_eq!(*preview, listed.original_schedule);
            assert!(matches!(
                listed.original_schedule,
                PlanningSchedule::Timed { start_unix_ms, .. }
                    if start_unix_ms == anchor + step * index as i64
            ));
        }
        let first = &listed.occurrences[0];
        let skipped = occurrence(
            service
                .change_occurrence(
                    &scope,
                    base + 2,
                    change("elapsed-skip", first, PlanningOccurrenceAction::Skip, None),
                )
                .expect("skip only the first occurrence"),
        );
        assert_eq!(skipped.status, PlanningOccurrenceStatus::Skipped);
        let after = service
            .list_recurrences(
                &scope,
                PlanningRecurrenceListRequest {
        archive: PlanningArchiveFilter::Active,
                    range: range("2096-02-01", "2096-02-02"),
                    limit: 10,
                    item_id: Some(item.item_id.clone()),
                },
            )
            .expect("read back skipped occurrence");
        assert_eq!(after.occurrences[0], skipped);
        assert_eq!(after.occurrences[1], listed.occurrences[1]);
    }
}
