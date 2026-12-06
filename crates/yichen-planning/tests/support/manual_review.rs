use chrono::DateTime;
use postgres::Client;
use postgres::types::Type;
use yichen_contracts::*;
use yichen_planning::{PlanningErrorKind,PlanningScope,PostgresPlanningService};

const DAY:u64=86_400_000;
const BASE:u64=1_790_841_600_000;
fn pre(item:&PlanningItem)->RevisionedWritePrecondition {
    RevisionedWritePrecondition {target_type:"planning.item".into(),target_id:item.item_id.clone(),expected_revision:item.revision}
}
fn get(service:&PostgresPlanningService,scope:&PlanningScope,id:&str)->PlanningItem {
    service.get(scope,PlanningItemGetRequest {item_id:id.into()}).expect("full fact").item
}
fn task(service:&PostgresPlanningService,scope:&PlanningScope,id:&str,parent:Option<&str>,now:u64)->PlanningItem {
    service.create_task(scope,now,PlanningTaskCreateRequest {mutation_id:format!("create-{id}"),title:id.into(),body:format!("Body for {id}"),notes:format!("Notes for {id}"),parent_task_id:parent.map(str::to_owned),task_date:None}).expect("task").receipt.item
}
fn toggle(service:&PostgresPlanningService,scope:&PlanningScope,id:&str,completed:bool,now:u64,mutation:&str)->PlanningItem {
    let current=get(service,scope,id);
    service.complete_task(scope,now,PlanningTaskCompleteRequest {mutation_id:mutation.into(),precondition:pre(&current),completed}).expect("leaf completion").receipt.item
}
fn update(service:&PostgresPlanningService,scope:&PlanningScope,current:&PlanningItem,parent:Option<String>,now:u64,mutation:&str)->PlanningItem {
    service.update_task(scope,now,PlanningTaskUpdateRequest {mutation_id:mutation.into(),precondition:pre(current),title:current.title.clone(),body:current.body.clone(),notes:current.notes.clone(),parent_task_id:parent,task_date:current.task_date.clone()}).expect("tree write").receipt.item
}
fn archive_date(now: u64) -> String {
    DateTime::from_timestamp_millis(now as i64).expect("time").format("%Y-%m-%d").to_string()
}
fn maintain(service:&PostgresPlanningService,scope:&PlanningScope,now:u64) {
    service.maintain_archives(scope,now,&archive_date(now)).expect("autonomous domain maintenance");
}

pub fn assert_task_archive_contracts(service:&PostgresPlanningService) {
    let scope=PlanningScope::new("review-task-boundary").expect("scope");
    assert!(service.maintain_archives_observed(&scope, BASE, &archive_date(BASE)).unwrap().is_none(),
        "a scope without archive state does not claim a completed observation");
    let root=task(service,&scope,"root",None,BASE);
    let child=task(service,&scope,"child",Some(&root.item_id),BASE);
    let unrelated=task(service,&scope,"unrelated",None,BASE);
    toggle(service,&scope,&child.item_id,true,BASE+1,"done-child");
    let complete=get(service,&scope,&root.item_id);
    assert_eq!(complete.completed_at_unix_ms,Some(BASE+1));
    let mut edited=complete.clone();edited.title="Edited root".into();edited.body="Content independent of notes".into();edited.notes="Preserve full notes".into();edited.task_date=Some("2026-11-01".into());
    let edited=update(service,&scope,&edited,None,BASE+500,"metadata-root");
    assert_eq!(edited.completed_at_unix_ms,Some(BASE+1),"metadata and date do not restart uninterrupted completion");
    let not_archived=PlanningItemDeleteRequest {mutation_id:"too-soon-delete".into(),precondition:pre(&edited)};
    assert_eq!(service.delete_item(&scope,BASE+1000,not_archived).expect_err("only archived branches can be deleted").kind(),PlanningErrorKind::ItemNotArchived);
    let checked = service.maintain_archives_observed(&scope, BASE+DAY, &archive_date(BASE+DAY))
        .expect("archive check").expect("committed check without an eligible task");
    assert_eq!(checked.change_cursor, None);
    assert!(!get(service,&scope,&root.item_id).effectively_archived,"one millisecond before 24 hours");
    assert!(!get(service,&scope,&child.item_id).effectively_archived,"complete ancestor protects child from premature individual archive");
    let changed = service.maintain_archives_observed(&scope, BASE+DAY+1, &archive_date(BASE+DAY+1))
        .expect("archive execution").expect("committed archive");
    assert!(changed.change_cursor.is_some());
    let archived=get(service,&scope,&root.item_id);assert!(archived.archived_at_unix_ms.is_some());
    let child=get(service,&scope,&child.item_id);assert!(child.effectively_archived);assert!(child.archived_at_unix_ms.is_none());
    let tree=service.task_tree_get(&scope,PlanningTaskTreeGetRequest {task_id:child.item_id.clone()}).expect("complete tree includes archived descendants");
    assert_eq!(tree.root_task_id,root.item_id);assert_eq!(tree.items.len(),2);assert_eq!(tree.items[0].body,"Content independent of notes");assert_eq!(tree.items[0].notes,"Preserve full notes");
    assert_eq!(service.delete_item(&scope,BASE+DAY+2,PlanningItemDeleteRequest {mutation_id:"stale-delete".into(),precondition:pre(&root)}).expect_err("CAS survives automatic archive").kind(),PlanningErrorKind::RevisionConflict);
    let deletion=PlanningItemDeleteRequest {mutation_id:"delete-root".into(),precondition:pre(&archived)};
    let result=service.delete_item(&scope,BASE+DAY+2,deletion.clone()).expect("delete archived whole branch");
    assert_eq!(result.receipt.action,PlanningMutationAction::ItemDelete);
    assert_eq!(result.receipt.item.item_id,root.item_id);
    assert_eq!(service.get(&scope,PlanningItemGetRequest {item_id:child.item_id}).expect_err("descendant removed").kind(),PlanningErrorKind::NotFound);
    let replay=service.delete_item(&scope,BASE+DAY+3,deletion.clone()).expect("delete replay after fact removed");assert!(replay.replayed);assert_eq!(replay.receipt,result.receipt);
    let mut changed=deletion;changed.precondition.expected_revision+=1;
    assert_eq!(service.delete_item(&scope,BASE+DAY+4,changed).expect_err("same mutation key changed input").kind(),PlanningErrorKind::MutationConflict);
    assert_eq!(get(service,&scope,&unrelated.item_id),unrelated,"ordinary unrelated task is untouched");

    let scope=PlanningScope::new("review-task-reopen").expect("scope");
    let root=task(service,&scope,"root",None,BASE);
    let child=task(service,&scope,"child",Some(&root.item_id),BASE);
    toggle(service,&scope,&child.item_id,true,BASE+10,"first-completion");
    toggle(service,&scope,&child.item_id,false,BASE+DAY-10,"reopen");
    assert_eq!(get(service,&scope,&root.item_id).completed_at_unix_ms,None);
    toggle(service,&scope,&child.item_id,true,BASE+DAY,"again-completed");
    assert_eq!(get(service,&scope,&root.item_id).completed_at_unix_ms,Some(BASE+DAY));
    maintain(service,&scope,BASE+2*DAY-1);assert!(!get(service,&scope,&root.item_id).effectively_archived);
    let next_parent=task(service,&scope,"new-parent",None,BASE+2*DAY);
    let child=get(service,&scope,&child.item_id);
    update(service,&scope,&child,Some(next_parent.item_id.clone()),BASE+2*DAY,"reparent-complete-child");
    assert_eq!(get(service,&scope,&next_parent.item_id).completed_at_unix_ms,Some(BASE+2*DAY));
    assert_eq!(get(service,&scope,&root.item_id).task_status,Some(PlanningTaskStatus::Todo));
    maintain(service,&scope,BASE+3*DAY-1);assert!(!get(service,&scope,&next_parent.item_id).effectively_archived);
    maintain(service,&scope,BASE+3*DAY);assert!(get(service,&scope,&next_parent.item_id).effectively_archived);

    let scope=PlanningScope::new("review-task-structure").expect("scope");
    let root=task(service,&scope,"root",None,BASE);
    let a=task(service,&scope,"a",Some(&root.item_id),BASE);
    let b=task(service,&scope,"b",Some(&root.item_id),BASE);
    toggle(service,&scope,&a.item_id,true,BASE+1,"complete-a");toggle(service,&scope,&b.item_id,true,BASE+2,"complete-b");
    let b=get(service,&scope,&b.item_id);
    let archived=service.archive(&scope,BASE+500,PlanningArchiveRequest {mutation_id:"archive-b".into(),precondition:pre(&b)}).expect("archive structural member").receipt.item;
    assert_eq!(get(service,&scope,&root.item_id).completed_at_unix_ms,Some(BASE+500));
    service.restore(&scope,BASE+700,PlanningRestoreRequest {mutation_id:"restore-b".into(),precondition:pre(&archived)}).expect("restore completed member");
    assert_eq!(get(service,&scope,&root.item_id).completed_at_unix_ms,Some(BASE+700));
    let leaf_page=service.list_items(&scope,PlanningItemsListRequest {page:PageRequest {limit:1,cursor:None},filters:PlanningListFilters {kinds:vec![PlanningItemKind::Task],parent_task_id:Some(root.item_id.clone()),..Default::default()}}).expect("one row page");
    assert_eq!(leaf_page.items.len(),1);assert!(leaf_page.next_cursor.is_some());
    let metric=service.get(&scope,PlanningItemGetRequest {item_id:root.item_id.clone()}).expect("whole denominator").task_progress.expect("metric");assert_eq!(metric.total_leaf_tasks,2);assert_eq!(metric.completed_leaf_tasks,2);
    maintain(service,&scope,BASE+DAY+699);assert!(!get(service,&scope,&root.item_id).effectively_archived);
    maintain(service,&scope,BASE+DAY+700);assert!(get(service,&scope,&root.item_id).effectively_archived);
}

fn instant(value:&str)->u64 {DateTime::parse_from_rfc3339(value).expect("instant").timestamp_millis() as u64}
fn day(start:&str,end:&str)->PlanningSchedule {PlanningSchedule::AllDay {start_date:start.into(),end_date:end.into()}}
fn occurrences(service:&PostgresPlanningService,scope:&PlanningScope,archive:PlanningArchiveFilter)->PlanningRecurrenceListResult {
    service.list_recurrences(scope,PlanningRecurrenceListRequest {range:PlanningDateRange {start_date:"2026-10-01".into(),end_date:"2026-10-06".into(),time_zone:"Asia/Hong_Kong".into()},limit:100,item_id:None,archive}).expect("bounded domain history")
}
fn occurrence_change(service:&PostgresPlanningService,scope:&PlanningScope,value:&PlanningOccurrence,action:PlanningOccurrenceAction,schedule:Option<PlanningSchedule>,id:&str,now:u64)->PlanningScheduleMutationResult {
    service.change_occurrence(scope,now,PlanningOccurrenceChangeRequest {mutation_id:id.into(),series_id:value.series_id.clone(),occurrence_id:value.occurrence_id.clone(),expected_revision:value.revision,action,original_schedule:value.original_schedule.clone(),schedule}).expect("occurrence CAS")
}

pub fn assert_event_occurrence_archive_contracts(service:&PostgresPlanningService,probe:&mut Client) {
    let timestamp=probe.prepare("SELECT to_char(to_timestamp($1::bigint::numeric/1000) AT TIME ZONE $2::text,'YYYY-MM-DD') AS local_date")
        .expect("archive timestamp expression");
    assert_eq!(timestamp.params(),&[Type::INT8,Type::TEXT],"millisecond timestamps bind as i64 before numeric division");
    let after_midnight=instant("2026-10-03T00:00:00.001+08:00") as i64;
    assert_eq!(probe.query_one(&timestamp,&[&after_midnight,&"Asia/Hong_Kong"]).expect("typed millisecond binding").get::<_,String>("local_date"),"2026-10-03");
    let scope=PlanningScope::new("review-occurrence-archive").expect("scope");
    let now=instant("2026-10-01T09:00:00+08:00");
    let event=service.create_event(&scope,now,PlanningEventCreateRequest {mutation_id:"recurring-event".into(),title:"Daily".into(),notes:"Keep full event".into(),schedule:day("2026-10-01","2026-10-02")}).expect("event").receipt.item;
    service.set_recurrence(&scope,now,PlanningRecurrenceSetRequest {mutation_id:"daily-rule".into(),item_id:event.item_id.clone(),expected_series_revision:None,
        rule:PlanningRecurrenceRule::Interval {frequency:PlanningRepeatFrequency::Daily,interval:1,weekdays:vec![],month_days:vec![],count:Some(4),until_date:None},
        anchor_schedule:event.schedule.clone().expect("schedule"),time_zone:"Asia/Hong_Kong".into()}).expect("future rule");
    let initial=occurrences(service,&scope,PlanningArchiveFilter::Active);assert_eq!(initial.occurrences.len(),4);
    let moved=&initial.occurrences[1];occurrence_change(service,&scope,moved,PlanningOccurrenceAction::Reschedule,Some(day("2026-10-05","2026-10-06")),"reschedule-second",now);
    let skipped=&initial.occurrences[2];occurrence_change(service,&scope,skipped,PlanningOccurrenceAction::Skip,None,"skip-third",now);
    let single=service.create_event(&scope,now,PlanningEventCreateRequest {mutation_id:"single-day".into(),title:"Past single".into(),notes:String::new(),schedule:day("2026-10-01","2026-10-02")}).expect("single day").receipt.item;
    let timed=service.create_event(&scope,now,PlanningEventCreateRequest {mutation_id:"timed-today".into(),title:"Today timed".into(),notes:String::new(),schedule:PlanningSchedule::Timed {start_unix_ms:instant("2026-10-02T11:00:00+08:00") as i64,end_unix_ms:instant("2026-10-02T12:00:00+08:00") as i64,time_zone:"Asia/Hong_Kong".into()}}).expect("timed today").receipt.item;
    let midnight=service.create_event(&scope,now,PlanningEventCreateRequest {mutation_id:"ends-at-midnight".into(),title:"Exact midnight".into(),notes:String::new(),schedule:PlanningSchedule::Timed {start_unix_ms:instant("2026-10-02T23:00:00+08:00") as i64,end_unix_ms:instant("2026-10-03T00:00:00+08:00") as i64,time_zone:"Asia/Hong_Kong".into()}}).expect("midnight boundary").receipt.item;
    let midnight_plus_ms=service.create_event(&scope,now,PlanningEventCreateRequest {mutation_id:"ends-after-midnight".into(),title:"One millisecond on next date".into(),notes:String::new(),schedule:PlanningSchedule::Timed {start_unix_ms:instant("2026-10-02T23:00:00+08:00") as i64,end_unix_ms:after_midnight,time_zone:"Asia/Hong_Kong".into()}}).expect("millisecond boundary").receipt.item;
    let oct2=instant("2026-10-02T14:00:00+08:00");service.maintain_archives(&scope,oct2,"2026-10-02").expect("date transition");
    assert!(get(service,&scope,&single.item_id).effectively_archived);assert!(!get(service,&scope,&timed.item_id).effectively_archived,"date, not elapsed time today, controls event archive");
    assert!(!get(service,&scope,&event.item_id).effectively_archived,"original date never archives active recurring series");
    let history=occurrences(service,&scope,PlanningArchiveFilter::Archived);assert_eq!(history.occurrences.len(),1);assert_eq!(history.occurrences[0].revision,0,"virtual historical occurrence is not a materialized whole history");assert_eq!(history.series[0].state,PlanningRecurrenceState::Active);
    let old=history.occurrences[0].clone();
    let deleted=occurrence_change(service,&scope,&old,PlanningOccurrenceAction::Delete,None,"delete-first-history",oct2);
    assert!(matches!(deleted.receipt.result,PlanningScheduleOperationValue::Occurrence {ref occurrence} if occurrence.status==PlanningOccurrenceStatus::Deleted));
    let replay=occurrence_change(service,&scope,&old,PlanningOccurrenceAction::Delete,None,"delete-first-history",oct2+1);assert!(replay.replayed);assert_eq!(replay.receipt,deleted.receipt);
    let oct3=instant("2026-10-03T12:00:00+08:00");service.maintain_archives(&scope,oct3,"2026-10-03").expect("midnight date transition");
    assert!(get(service,&scope,&midnight.item_id).effectively_archived,"exclusive midnight end last occupies the previous date");
    assert!(!get(service,&scope,&midnight_plus_ms.item_id).effectively_archived,"one millisecond after midnight still occupies this date");
    let oct4=instant("2026-10-04T08:00:00+08:00");service.maintain_archives(&scope,oct4,"2026-10-04").expect("later date");
    assert!(get(service,&scope,&timed.item_id).effectively_archived);
    assert!(get(service,&scope,&midnight_plus_ms.item_id).effectively_archived,"archive after the final occupied date passes");
    let history=occurrences(service,&scope,PlanningArchiveFilter::Archived);assert_eq!(history.occurrences.len(),1);assert_eq!(history.occurrences[0].occurrence_id,skipped.occurrence_id);assert_eq!(history.occurrences[0].status,PlanningOccurrenceStatus::Archived);
    assert_eq!(probe.query_one("SELECT status FROM yichen_planning.occurrences WHERE scope_id=$1 AND occurrence_id=$2",&[&scope.workspace_id(),&skipped.occurrence_id]).expect("skip exception preserved beneath archive projection").get::<_,String>(0),"skipped");
    let active=occurrences(service,&scope,PlanningArchiveFilter::Active);assert_eq!(active.occurrences.len(),2);assert_eq!(active.series[0].state,PlanningRecurrenceState::Active);assert!(active.occurrences.iter().any(|o|o.occurrence_id==moved.occurrence_id && o.schedule==day("2026-10-05","2026-10-06")));
    let all=occurrences(service,&scope,PlanningArchiveFilter::All);assert!(!all.occurrences.iter().any(|o|o.occurrence_id==old.occurrence_id),"deleted history must never regenerate");
    let request=PlanningOccurrenceChangeRequest {mutation_id:"reopen-tombstone".into(),series_id:old.series_id,occurrence_id:old.occurrence_id,expected_revision:1,action:PlanningOccurrenceAction::Reopen,original_schedule:old.original_schedule,schedule:None};
    assert_eq!(service.change_occurrence(&scope,oct4,request).expect_err("deleted occurrence cannot be reopened").kind(),PlanningErrorKind::StateConflict);
}
