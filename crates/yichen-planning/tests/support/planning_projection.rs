use std::collections::BTreeMap;
use std::fs::{self,OpenOptions};
use std::io::{self,Read,Write};
use std::path::{Component,Path,PathBuf};
use std::time::Instant;

use postgres::Client;
use serde::Serialize;
use sha2::{Digest,Sha256};
use yichen_contracts::*;
use yichen_planning::{PlanningErrorKind,PlanningScope,PostgresPlanningService};

const BASE:u64=1_790_841_600_000;
fn pre(item:&PlanningItem)->RevisionedWritePrecondition {
    RevisionedWritePrecondition {target_type:"planning.item".into(),target_id:item.item_id.clone(),expected_revision:item.revision}
}
fn request(id:&str,parent:Option<&str>)->PlanningTaskCreateRequest {
    PlanningTaskCreateRequest {mutation_id:id.into(),title:id.into(),body:"projection fixture".into(),notes:String::new(),parent_task_id:parent.map(str::to_owned),task_date:None}
}
fn get(service:&PostgresPlanningService,scope:&PlanningScope,id:&str)->PlanningItem {
    service.get(scope,PlanningItemGetRequest {item_id:id.into()}).expect("indexed item").item
}
fn metadata(item:&PlanningItem,id:&str,parent:Option<String>)->PlanningTaskUpdateRequest {
    PlanningTaskUpdateRequest {mutation_id:id.into(),precondition:pre(item),title:format!("edit-{id}"),body:item.body.clone(),notes:item.notes.clone(),parent_task_id:parent,task_date:item.task_date.clone()}
}

pub struct LegacyFixture { receipt:PlanningOperationReceipt,request:PlanningTaskCreateRequest,rows:Vec<(String,String,Option<i64>)>,migration_floor:i64 }
pub fn seed_v6_fixture(probe:&mut Client)->LegacyFixture {
    probe.batch_execute("INSERT INTO yichen_planning.scope_state VALUES('projection-v6',4);
        INSERT INTO yichen_planning.items(scope_id,item_id,kind,title,notes,task_status,parent_task_id,
            completed_at_unix_ms,archived_at_unix_ms,created_at_unix_ms,updated_at_unix_ms,revision,sort_value)
        VALUES('projection-v6','v6-root','task','root','','todo',NULL,NULL,NULL,1790841600000,1790841600000,1,9223372036854775807),
            ('projection-v6','v6-leaf','task','leaf','','completed','v6-root',1790841600010,NULL,1790841600000,1790841600010,2,9223372036854775807),
            ('projection-v6','v6-archived','task','archived','','todo','v6-root',NULL,1790841600030,1790841600000,1790841600030,2,9223372036854775807),
            ('projection-v6','v6-hidden','task','hidden','','completed','v6-archived',1790841600010,NULL,1790841600000,1790841600010,2,9223372036854775807),
            ('projection-v6','v6-missing-clock','task','missing clock','','completed',NULL,1790841600010,NULL,1790841600000,1790841600010,2,9223372036854775807);
        INSERT INTO yichen_planning.task_completion_state VALUES
            ('projection-v6','v6-root','old-root-fingerprint',1790841600020),
            ('projection-v6','v6-leaf','old-leaf-fingerprint',1790841600015),
            ('projection-v6','v6-archived','archived',NULL),('projection-v6','v6-hidden','archived',NULL)").expect("v6 real rows");
    let request=request("v6-create",None);
    let item=PlanningItem {item_id:"v6-root".into(),kind:PlanningItemKind::Task,title:request.title.clone(),body:request.body.clone(),notes:String::new(),schedule:None,
        task_status:Some(PlanningTaskStatus::Todo),parent_task_id:None,task_date:None,task_has_children:false,effectively_archived:false,
        completed_at_unix_ms:None,archived_at_unix_ms:None,created_at_unix_ms:BASE,updated_at_unix_ms:BASE,revision:1};
    let receipt=PlanningOperationReceipt {mutation_id:request.mutation_id.clone(),action:PlanningMutationAction::TaskCreate,committed_at_unix_ms:BASE,item,change_cursor:1};
    #[derive(Serialize)]
    #[serde(tag="action",content="request",rename_all="snake_case")]
    enum LegacyMutation<'a> {TaskCreate(&'a PlanningTaskCreateRequest)}
    let hash=Sha256::digest(serde_json::to_vec(&LegacyMutation::TaskCreate(&request)).expect("legacy hash")).to_vec();
    let json=serde_json::to_value(&receipt).expect("legacy receipt");
    probe.execute("INSERT INTO yichen_planning.operations VALUES('projection-v6',$1,$2,$3)",&[&request.mutation_id,&hash,&json]).expect("v6 receipt");
    let rows=probe.query("SELECT task_id,fingerprint,completed_since_unix_ms FROM yichen_planning.task_completion_state WHERE scope_id='projection-v6' ORDER BY task_id",&[])
        .expect("v6 clock snapshot").iter().map(|r|(r.get(0),r.get(1),r.get(2))).collect();
    let migration_floor=probe.query_one("SELECT floor(extract(epoch FROM clock_timestamp())*1000)::bigint",&[]).expect("pre-migration wall marker").get(0);
    LegacyFixture {receipt,request,rows,migration_floor}
}
pub fn assert_v6_fixture(service:&PostgresPlanningService,probe:&mut Client,legacy:&LegacyFixture) {
    let rows:Vec<(String,String,Option<i64>)>=probe.query("SELECT task_id,fingerprint,completed_since_unix_ms FROM yichen_planning.task_completion_state WHERE scope_id='projection-v6' AND task_id<>'v6-missing-clock' ORDER BY task_id",&[])
        .expect("v7 clock snapshot").iter().map(|r|(r.get(0),r.get(1),r.get(2))).collect();
    assert_eq!(rows,legacy.rows,"migration does not reset or rewrite v6 continuity facts");
    let clock=probe.query_one("SELECT completed_since_unix_ms FROM yichen_planning.task_completion_state WHERE scope_id='projection-v6' AND task_id='v6-missing-clock'",&[]).expect("missing clock backfill").get::<_,Option<i64>>(0).expect("completed legacy leaf gets a conservative new clock");
    assert!(clock>=legacy.migration_floor && clock>=BASE as i64,"missing clock cannot assert uninterrupted completion since the old raw leaf timestamp");
    let scope=PlanningScope::new("projection-v6").expect("scope");
    assert_eq!(get(service,&scope,"v6-root").completed_at_unix_ms,Some(BASE+20));
    assert_eq!(get(service,&scope,"v6-leaf").completed_at_unix_ms,Some(BASE+15));
    assert!(get(service,&scope,"v6-hidden").effectively_archived);
    let replay=service.create_task(&scope,BASE+100,legacy.request.clone()).expect("historical replay");
    assert!(replay.replayed);assert_eq!(replay.receipt,legacy.receipt);
    assert_eq!(service.operation(&scope,PlanningOperationGetRequest {mutation_id:legacy.request.mutation_id.clone()}).expect("old receipt lookup").receipt,Some(legacy.receipt.clone()));
}

pub fn seed_v6_depth_fixture(probe:&mut Client) {
    probe.batch_execute("INSERT INTO yichen_planning.scope_state VALUES('projection-depth',0);
        INSERT INTO yichen_planning.items(scope_id,item_id,kind,title,notes,task_status,parent_task_id,
            created_at_unix_ms,updated_at_unix_ms,revision,sort_value)
        SELECT 'projection-depth','depth-'||n,'task','depth fixture','','todo',
            CASE WHEN n=1 THEN NULL ELSE 'depth-'||(n-1) END,
            1790841600000,1790841600000,1,9223372036854775807
        FROM generate_series(1,5001) n ORDER BY n").expect("one bulk legacy depth fixture, without per-node service writes");
}
pub fn assert_depth_boundary(service:&PostgresPlanningService,probe:&mut Client) {
    let scope=PlanningScope::new("projection-depth").expect("scope");
    assert_eq!(service.get(&scope,PlanningItemGetRequest {item_id:"depth-1".into()}).expect("5000-deep migration accepted").task_progress.expect("root progress").total_leaf_tasks,1);
    assert!(!get(service,&scope,"depth-5000").task_has_children);
    assert_eq!(probe.query_one("SHOW statement_timeout",&[]).expect("ordinary timeout").get::<_,String>(0),"5s");
    let started=Instant::now();
    assert_eq!(service.create_task(&scope,BASE+100,request("depth-service-overflow",Some("depth-5000")))
        .expect_err("supported writer rejects excessive depth before DB insert").kind(),PlanningErrorKind::InvalidRequest);
    eprintln!("planning-depth service_reject_5001_ms={}",started.elapsed().as_millis());
    {
        let mut tx=probe.transaction().expect("rollback-only valid depth fixture");
        tx.execute("DELETE FROM yichen_planning.items WHERE scope_id='projection-depth' AND item_id='depth-5000'",&[]).expect("remove synthetic leaf inside rollback");
        let started=Instant::now();
        tx.batch_execute("INSERT INTO yichen_planning.items(scope_id,item_id,kind,title,notes,task_status,parent_task_id,
            created_at_unix_ms,updated_at_unix_ms,revision,sort_value)
            VALUES('projection-depth','depth-5000','task','valid boundary','','todo','depth-4999',1790841600000,1790841600000,1,9223372036854775807)")
            .expect("DB guard accepts exact depth 5000 within unchanged timeout");
        eprintln!("planning-depth trigger_accept_5000_ms={}",started.elapsed().as_millis());
        tx.rollback().expect("restore item, rollup, clock and dirty fence");
    }
    let started=Instant::now();
    let error=probe.batch_execute("INSERT INTO yichen_planning.items(scope_id,item_id,kind,title,notes,task_status,parent_task_id,
        created_at_unix_ms,updated_at_unix_ms,revision,sort_value)
        VALUES('projection-depth','depth-5001','task','too deep','','todo','depth-5000',1790841600000,1790841600000,1,9223372036854775807)").expect_err("DB guard rejects depth 5001");
    assert_eq!(error.as_db_error().expect("database guard, not timeout/transport").message(),"Planning task cycle or excessive depth");
    eprintln!("planning-depth trigger_reject_5001_ms={}",started.elapsed().as_millis());
    assert_eq!(probe.query_one("SELECT count(*) FROM yichen_planning.items WHERE scope_id='projection-depth'",&[]).expect("failed insert rollback").get::<_,i64>(0),5000);
    get(service,&scope,"depth-1");
}

#[derive(Clone)]
struct Node {parent:Option<String>,completed:Option<u64>,archived:bool,created:u64}
fn nodes(probe:&mut Client,scope:&PlanningScope)->BTreeMap<String,Node> {
    probe.query("SELECT item_id,parent_task_id,completed_at_unix_ms,archived_at_unix_ms,created_at_unix_ms FROM yichen_planning.items WHERE scope_id=$1 AND kind='task'",&[&scope.workspace_id()])
        .expect("independent raw facts").iter().map(|r|(r.get(0),Node {parent:r.get(1),completed:r.get::<_,Option<i64>>(2).map(|v|v as u64),archived:r.get::<_,Option<i64>>(3).is_some(),created:r.get::<_,i64>(4) as u64})).collect()
}
fn children<'a>(all:&'a BTreeMap<String,Node>,id:&'a str)->impl Iterator<Item=(&'a String,&'a Node)> {
    all.iter().filter(move |(_,node)|node.parent.as_deref()==Some(id))
}
fn effective(all:&BTreeMap<String,Node>,id:&str)->bool {
    let node=&all[id];node.archived || node.parent.as_ref().is_some_and(|parent|effective(all,parent))
}
fn counts(all:&BTreeMap<String,Node>,id:&str)->(u64,u64) {
    if effective(all,id) { return (0,0); }
    let descendants=children(all,id).map(|(child,_)|counts(all,child)).collect::<Vec<_>>();
    if descendants.is_empty() { (1,u64::from(all[id].completed.is_some())) }
    else { descendants.into_iter().fold((0,0),|(t,c),(a,b)|(t+a,c+b)) }
}
fn fingerprint(all:&BTreeMap<String,Node>,id:&str)->String {
    if effective(all,id) { return "archived".into(); }
    let node=&all[id];
    let mut members=vec![format!("{id}:{:?}:{}:{:?}",node.parent,children(all,id).next().is_some(),node.completed)];
    for (child,_) in children(all,id) {
        if !effective(all,child) { members.push(fingerprint(all,child)); }
    }
    members.join("|")
}
type Clocks=BTreeMap<String,(String,Option<u64>)>;
fn assert_oracle(service:&PostgresPlanningService,probe:&mut Client,scope:&PlanningScope,clocks:&mut Clocks,now:u64) {
    let all=nodes(probe,scope);
    for (id,node) in &all {
        let (total,completed)=counts(&all,id);
        let fact=fingerprint(&all,id);
        let clock=if total>0 && total==completed {
            clocks.get(id).filter(|(old,clock)|old==&fact && clock.is_some()).and_then(|(_,clock)|*clock).or(Some(now.max(node.created)))
        } else { None };
        clocks.insert(id.clone(),(fact,clock));
        let result=service.get(scope,PlanningItemGetRequest {item_id:id.clone()}).expect("oracle item");
        let leaf=children(&all,id).next().is_none();
        assert_eq!(result.item.task_has_children,!leaf,"children {id}");
        assert_eq!(result.item.effectively_archived,effective(&all,id),"archive {id}");
        let expected=if leaf {if node.completed.is_some() {PlanningTaskStatus::Completed} else {PlanningTaskStatus::Todo}}
            else if total>0 && total==completed {PlanningTaskStatus::Completed} else if completed>0 {PlanningTaskStatus::InProgress} else {PlanningTaskStatus::Todo};
        assert_eq!(result.item.task_status,Some(expected),"status {id}");
        assert_eq!(result.item.completed_at_unix_ms,if leaf {clock.or(node.completed)} else {clock},"clock {id}");
        let progress=result.task_progress.expect("progress");assert_eq!((progress.total_leaf_tasks,progress.completed_leaf_tasks),(total,completed),"counts {id}");
    }
    clocks.retain(|id,_|all.contains_key(id));
    let page=service.list_items(scope,PlanningItemsListRequest {page:PageRequest {limit:3,cursor:None},filters:PlanningListFilters {kinds:vec![PlanningItemKind::Task],archive:PlanningArchiveFilter::All,..Default::default()}}).expect("oracle page");
    for progress in page.task_progress {assert_eq!((progress.total_leaf_tasks,progress.completed_leaf_tasks),counts(&all,&progress.task_id));}
}

pub fn assert_projection_contracts(service:&PostgresPlanningService,probe:&mut Client,
    diagnostics:Option<&mut ProjectionDiagnostics>,connect:&mut dyn FnMut()->Client) {
    let scope=PlanningScope::new("projection-random-small").expect("scope");
    let mut order:Vec<String>=Vec::new();let mut clocks=Clocks::new();let mut random=0x9e3779b97f4a7c15_u64;
    for step in 0..210 {
        random^=random<<13;random^=random>>7;random^=random<<17;
        let all=nodes(probe,&scope);order.retain(|id|all.contains_key(id));
        let chosen=if order.is_empty() {None} else {Some(order[random as usize%order.len()].clone())};
        let now=BASE+step+100;let mutation=format!("random-{step}");
        if chosen.is_none() || step%7==0 {
            let parent=chosen.as_deref().filter(|id|!effective(&all,id));
            let item=service.create_task(&scope,now,request(&mutation,parent)).expect("random create").receipt.item;order.push(item.item_id);
        } else {
            let id=chosen.expect("chosen");let item=get(service,&scope,&id);
            match step%7 {
                1 if !item.effectively_archived => {service.update_task(&scope,now,metadata(&item,&mutation,item.parent_task_id.clone())).expect("metadata");}
                2 if !item.effectively_archived && !item.task_has_children => {service.complete_task(&scope,now,PlanningTaskCompleteRequest {mutation_id:mutation,precondition:pre(&item),completed:item.task_status!=Some(PlanningTaskStatus::Completed)}).expect("toggle");}
                3 if !item.effectively_archived => {
                    let target=order[(random>>16) as usize%order.len()].clone();let mut ancestor=Some(target.as_str());let mut cycle=false;
                    while let Some(parent)=ancestor {if parent==id {cycle=true;break;} ancestor=all[parent].parent.as_deref();}
                    let parent=if cycle || effective(&all,&target) || random&1==0 {None} else {Some(target)};
                    service.update_task(&scope,now,metadata(&item,&mutation,parent)).expect("reparent");
                }
                4 if !item.effectively_archived => {service.archive(&scope,now,PlanningArchiveRequest {mutation_id:mutation,precondition:pre(&item)}).expect("archive branch");}
                5 if item.archived_at_unix_ms.is_some() && item.parent_task_id.as_ref().is_none_or(|parent|!effective(&all,parent)) => {service.restore(&scope,now,PlanningRestoreRequest {mutation_id:mutation,precondition:pre(&item)}).expect("restore branch");}
                6 if item.effectively_archived => {service.delete_item(&scope,now,PlanningItemDeleteRequest {mutation_id:mutation,precondition:pre(&item)}).expect("delete archived branch");}
                _ => {}
            }
        }
        assert_oracle(service,probe,&scope,&mut clocks,now);
    }
    assert_fence(service,probe);
    assert_rollbacks(service,probe);
    if std::env::var_os("YICHEN_PLANNING_PROJECTION_SCALE").is_some() {
        assert_scale(service,probe,diagnostics.expect("isolated collector configured before startup"),connect);
    }
}

fn assert_rollbacks(service:&PostgresPlanningService,probe:&mut Client) {
    let scope=PlanningScope::new("projection-rollback").expect("scope");
    let root=service.create_task(&scope,BASE,request("rollback-root",None)).expect("root").receipt.item;
    let root=service.complete_task(&scope,BASE+1,PlanningTaskCompleteRequest {mutation_id:"rollback-complete".into(),precondition:pre(&root),completed:true}).expect("completed root").receipt.item;
    let snapshot=|probe:&mut Client|->serde_json::Value {
        probe.query_one("SELECT jsonb_build_object('items',(SELECT jsonb_agg(to_jsonb(i) ORDER BY item_id) FROM yichen_planning.items i WHERE scope_id=$1),
            'projection',(SELECT jsonb_agg(to_jsonb(p) ORDER BY task_id) FROM yichen_planning.task_projection p WHERE scope_id=$1),
            'clocks',(SELECT jsonb_agg(to_jsonb(c) ORDER BY task_id) FROM yichen_planning.task_completion_state c WHERE scope_id=$1),
            'cursor',(SELECT change_cursor FROM yichen_planning.scope_state WHERE scope_id=$1),
            'dirty',(SELECT dirty FROM yichen_planning.task_projection_guard WHERE scope_id=$1))",&[&scope.workspace_id()]).expect("atomic snapshot").get(0)
    };
    let before=snapshot(probe);
    probe.batch_execute("CREATE FUNCTION yichen_planning.test_projection_late_failure() RETURNS trigger LANGUAGE plpgsql AS $$
        BEGIN IF NEW.scope_id='projection-rollback' THEN RAISE EXCEPTION 'test-only late failure'; END IF; RETURN NEW; END $$;
        CREATE TRIGGER test_projection_late_failure BEFORE UPDATE ON yichen_planning.scope_state FOR EACH ROW
            EXECUTE FUNCTION yichen_planning.test_projection_late_failure()").expect("isolated late failure fixture");
    assert!(service.create_task(&scope,BASE+2,request("rollback-after-projection",Some(&root.item_id))).is_err(),"failure after projection work rolls back create");
    assert_eq!(snapshot(probe),before,"item, projection, continuity clock, fence and cursor roll back together");
    assert!(service.maintain_archives(&scope,BASE+86_400_002,"2026-10-03").is_err(),"maintenance archive rolls back after projection work");
    assert_eq!(snapshot(probe),before,"maintenance is not a partial archive");
    probe.batch_execute("DROP TRIGGER test_projection_late_failure ON yichen_planning.scope_state;
        DROP FUNCTION yichen_planning.test_projection_late_failure()").expect("remove isolated failure injection");
    assert_eq!(get(service,&scope,&root.item_id),root);
}

fn assert_fence(service:&PostgresPlanningService,probe:&mut Client) {
    let scope=PlanningScope::new("projection-fence").expect("scope");
    let root=service.create_task(&scope,BASE,request("fence-root",None)).expect("root").receipt.item;
    let child=service.create_task(&scope,BASE,request("fence-child",Some(&root.item_id))).expect("child").receipt.item;
    let before=probe.query_one("SELECT change_cursor FROM yichen_planning.scope_state WHERE scope_id=$1",&[&scope.workspace_id()]).expect("cursor").get::<_,i64>(0);
    assert!(probe.execute("UPDATE yichen_planning.items SET parent_task_id=$3 WHERE scope_id=$1 AND item_id=$2",&[&scope.workspace_id(),&root.item_id,&child.item_id]).is_err(),"SQL cycle rejected");
    assert_eq!(get(service,&scope,&root.item_id).revision,root.revision,"failed SQL rolls back its fence");
    let event=service.create_event(&scope,BASE,PlanningEventCreateRequest {mutation_id:"fence-event".into(),title:"event".into(),notes:String::new(),schedule:PlanningSchedule::AllDay {start_date:"2026-10-01".into(),end_date:"2026-10-02".into()}}).expect("event").receipt.item;
    assert!(probe.execute("UPDATE yichen_planning.items SET parent_task_id=$3 WHERE scope_id=$1 AND item_id=$2",&[&scope.workspace_id(),&child.item_id,&event.item_id]).is_err(),"SQL event parent rejected");
    probe.execute("UPDATE yichen_planning.items SET title='SQL event metadata' WHERE scope_id=$1 AND item_id=$2",&[&scope.workspace_id(),&event.item_id]).expect("non task SQL");
    get(service,&scope,&root.item_id);
    {
        let mut tx=probe.transaction().expect("rollback fixture");
        tx.execute("UPDATE yichen_planning.items SET title='rolled back' WHERE scope_id=$1 AND item_id=$2",&[&scope.workspace_id(),&child.item_id]).expect("temporary dirty");
        assert!(tx.query_one("SELECT dirty FROM yichen_planning.task_projection_guard WHERE scope_id=$1",&[&scope.workspace_id()]).expect("in transaction fence").get::<_,bool>(0));
        tx.rollback().expect("rollback");
    }
    get(service,&scope,&root.item_id);
    probe.execute("UPDATE yichen_planning.items SET title='out of band task' WHERE scope_id=$1 AND item_id=$2",&[&scope.workspace_id(),&child.item_id]).expect("unsupported SQL dirties scope");
    assert_eq!(service.get(&scope,PlanningItemGetRequest {item_id:root.item_id.clone()}).expect_err("unrelated task read must fail closed").kind(),PlanningErrorKind::StorageIntegrity);
    assert_eq!(service.create_task(&scope,BASE+1,request("dirty-create",None)).expect_err("do not clear unknown dirty state").kind(),PlanningErrorKind::StorageIntegrity);
    assert_eq!(probe.query_one("SELECT change_cursor FROM yichen_planning.scope_state WHERE scope_id=$1",&[&scope.workspace_id()]).expect("no mutation effect").get::<_,i64>(0),before+1,"only event create advanced cursor");
    let replay=service.create_task(&scope,BASE+2,request("fence-root",None)).expect("old replay remains independent of dirty projection");assert!(replay.replayed);
}

fn assert_scale(service:&PostgresPlanningService,probe:&mut Client,diagnostics:&mut ProjectionDiagnostics,connect:&mut dyn FnMut()->Client) {
    let scope=PlanningScope::new("projection-scale-5000").expect("scope");
    let root=service.create_task(&scope,BASE,request("scale-root",None)).expect("scale root").receipt.item;
    let start=Instant::now();let mut last=root.clone();
    for index in 1..5000 {
        let tick=Instant::now();
        last=if index==4999 {
            let sample=diagnostics.service(connect(),"create-5000");let started=Instant::now();
            let result=sample.create_task(&scope,BASE+index,request(&format!("scale-{index}"),Some(&root.item_id))).expect("sampled production create").receipt.item;
            diagnostics.finish("create-5000",started.elapsed().as_nanos());result
        } else {service.create_task(&scope,BASE+index,request(&format!("scale-{index}"),Some(&root.item_id))).expect("new isolated fixture create").receipt.item};
        if index%1000==999 {eprintln!("planning-scale index={} total_ms={} last_mutation_ms={}",index+1,start.elapsed().as_millis(),tick.elapsed().as_millis());}
    }
    let counts=probe.query_one("SELECT (SELECT count(*) FROM yichen_planning.task_projection p WHERE p.scope_id=$1 AND p.xmin::text=i.xmin::text) AS projections,
        (SELECT count(*) FROM yichen_planning.task_completion_state c WHERE c.scope_id=$1 AND c.xmin::text=i.xmin::text) AS clocks
        FROM yichen_planning.items i WHERE i.scope_id=$1 AND i.item_id=$2",&[&scope.workspace_id(),&last.item_id]).expect("actual changed row work");
    assert_eq!(counts.get::<_,i64>(0),2,"one sibling insert writes only its own and root projection");assert_eq!(counts.get::<_,i64>(1),2);
    diagnostics.work("create-5000",serde_json::json!({"projection_tuples":2,"clock_tuples":2,"proof":"accepted item xmin equals modified tuple xmin"}));
    eprintln!("planning-scale actual_projection_rows=2 actual_clock_rows=2 tasks=5000 total_ms={}",start.elapsed().as_millis());
    probe.batch_execute("ANALYZE yichen_planning.items; ANALYZE yichen_planning.task_projection; ANALYZE yichen_planning.task_completion_state").expect("isolated fixture statistics");
    {
        let sample=diagnostics.service(connect(),"item");let started=Instant::now();
        sample.get(&scope,PlanningItemGetRequest {item_id:last.item_id.clone()}).expect("sampled exact production item");
        diagnostics.finish("item",started.elapsed().as_nanos());
    }
    {
        let sample=diagnostics.service(connect(),"page");let started=Instant::now();
        let page=sample.list_items(&scope,PlanningItemsListRequest {page:PageRequest {limit:1,cursor:None},filters:PlanningListFilters {kinds:vec![PlanningItemKind::Task],parent_task_id:Some(root.item_id.clone()),..Default::default()}}).expect("sampled exact production page");
        assert_eq!(page.items.len(),1);diagnostics.finish("page",started.elapsed().as_nanos());
    }
    let result=service.get(&scope,PlanningItemGetRequest {item_id:root.item_id.clone()}).expect("5000 denominator");
    assert_eq!(result.task_progress.expect("progress").total_leaf_tasks,4999);
    assert_eq!(service.task_tree_get(&scope,PlanningTaskTreeGetRequest {task_id:last.item_id.clone()}).expect("5000 full tree").items.len(),5000);
    let now=BASE+6000;let metadata=metadata(&last,"scale-metadata",last.parent_task_id.clone());
    let old=probe.query_one("SELECT p.xmin::text,c.xmin::text FROM yichen_planning.task_projection p JOIN yichen_planning.task_completion_state c USING(scope_id,task_id) WHERE p.scope_id=$1 AND p.task_id=$2",&[&scope.workspace_id(),&last.item_id]).expect("metadata before");
    {
        let sample=diagnostics.service(connect(),"metadata");let started=Instant::now();
        sample.update_task(&scope,now,metadata).expect("sampled metadata no projection writes");
        diagnostics.finish("metadata",started.elapsed().as_nanos());
    }
    let new=probe.query_one("SELECT p.xmin::text,c.xmin::text FROM yichen_planning.task_projection p JOIN yichen_planning.task_completion_state c USING(scope_id,task_id) WHERE p.scope_id=$1 AND p.task_id=$2",&[&scope.workspace_id(),&last.item_id]).expect("metadata after");
    assert_eq!((old.get::<_,String>(0),old.get::<_,String>(1)),(new.get::<_,String>(0),new.get::<_,String>(1)));
    let metadata_work=probe.query_one("SELECT (SELECT count(*) FROM yichen_planning.task_projection p WHERE p.scope_id=$1 AND p.xmin::text=i.xmin::text),
        (SELECT count(*) FROM yichen_planning.task_completion_state c WHERE c.scope_id=$1 AND c.xmin::text=i.xmin::text)
        FROM yichen_planning.items i WHERE i.scope_id=$1 AND i.item_id=$2",&[&scope.workspace_id(),&last.item_id]).expect("scope-wide metadata write count");
    assert_eq!((metadata_work.get::<_,i64>(0),metadata_work.get::<_,i64>(1)),(0,0),"no projection or clock tuple anywhere in scope was written by metadata transaction");
    diagnostics.work("metadata",serde_json::json!({"projection_tuples":0,"clock_tuples":0,"proof":"scope-wide zero tuples matching accepted metadata item xmin; target xmin unchanged"}));
    service.create_task(&scope,now+1,request("scale-overflow",Some(&root.item_id))).expect("ordinary task creation is not the tree response ceiling");
    assert_eq!(service.task_tree_get(&scope,PlanningTaskTreeGetRequest {task_id:root.item_id}).expect_err("full tree is still bounded at 5000").kind(),PlanningErrorKind::InvalidRequest);
}

pub fn assert_projection_recovery(service:&PostgresPlanningService) {
    let scope=PlanningScope::new("projection-v6").expect("scope");
    assert_eq!(get(service,&scope,"v6-root").completed_at_unix_ms,Some(BASE+20),"v6 clock survives cold restart");
    if std::env::var_os("YICHEN_PLANNING_PROJECTION_SCALE").is_some() {
        let scope=PlanningScope::new("projection-scale-5000").expect("scope");
        let root=service.operation(&scope,PlanningOperationGetRequest {mutation_id:"scale-root".into()}).expect("persisted scale receipt").receipt.expect("scale root").item;
        let result=service.get(&scope,PlanningItemGetRequest {item_id:root.item_id.clone()}).expect("cold scale root");
        assert_eq!(result.task_progress.expect("cold count").total_leaf_tasks,5000);
        assert_eq!(service.task_tree_get(&scope,PlanningTaskTreeGetRequest {task_id:root.item_id}).expect_err("cold response limit").kind(),PlanningErrorKind::InvalidRequest);
    }
}

#[derive(Serialize)]
struct Sample { label:String,application_name:String,pid:i32,auto_explain:String,wall_ns:Option<u64>,work:serde_json::Value }
pub struct ProjectionDiagnostics {cluster:PathBuf,evidence:PathBuf,auto_explain_available:bool,samples:Vec<Sample>}

fn evidence_directory_metadata(path:&Path)->io::Result<fs::Metadata> {
    let metadata=fs::symlink_metadata(path)?;
    #[cfg(windows)]
    let reparse={
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x400 != 0
    };
    #[cfg(not(windows))]
    let reparse=metadata.file_type().is_symlink();
    if !metadata.is_dir() || reparse {
        return Err(io::Error::new(io::ErrorKind::InvalidInput,"evidence path must use ordinary directories"));
    }
    Ok(metadata)
}

fn create_confined_evidence_base(workspace:&Path,requested:&Path)->io::Result<PathBuf> {
    if !requested.is_absolute() || requested.components().any(|part|matches!(part,Component::ParentDir)) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput,"evidence path must be absolute without traversal"));
    }
    let workspace=workspace.canonicalize()?;
    let mut existing=requested;
    let mut missing=Vec::new();
    // Resolve the existing ancestor before any mkdir: canonical Windows paths may
    // have a verbatim prefix even when the requested absolute path does not.
    loop {
        match evidence_directory_metadata(existing) {
            Ok(_)=>break,
            Err(error) if error.kind()==io::ErrorKind::NotFound=>{
                missing.push(existing.file_name().ok_or_else(||io::Error::new(io::ErrorKind::InvalidInput,"evidence ancestor"))?.to_owned());
                existing=existing.parent().ok_or_else(||io::Error::new(io::ErrorKind::InvalidInput,"evidence ancestor"))?;
            }
            Err(error)=>return Err(error),
        }
    }
    let mut resolved=existing.canonicalize()?;
    if !resolved.starts_with(&workspace) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied,"evidence path escaped workspace"));
    }
    // Canonicalization must not hide an interior junction/symlink, including one
    // pointing back inside the workspace. Validate the original existing chain.
    for ancestor in existing.ancestors() {
        evidence_directory_metadata(ancestor)?;
    }
    for name in missing.into_iter().rev() {
        let next=resolved.join(name);
        match fs::create_dir(&next) {
            Ok(())=>{},
            Err(error) if error.kind()==io::ErrorKind::AlreadyExists=>{},
            Err(error)=>return Err(error),
        }
        evidence_directory_metadata(&next)?;
        resolved=next.canonicalize()?;
        if !resolved.starts_with(&workspace) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied,"created evidence path escaped workspace"));
        }
    }
    Ok(resolved)
}

impl ProjectionDiagnostics {
    pub fn prepare(runtime:&Path,cluster:&Path,fixture:&Path)->Option<Self> {
        if std::env::var_os("YICHEN_PLANNING_PROJECTION_SCALE").is_none() {return None;}
        let workspace=PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().expect("workspace");
        let fixture=fixture.canonicalize().expect("new fixture");let cluster=cluster.canonicalize().expect("new cluster");
        assert!(fixture.starts_with(workspace.join("var/test/planning-postgres")) && cluster.parent()==Some(fixture.as_path()),"never configure an existing normal cluster");
        let evidence_base=std::env::var_os("YICHEN_PLANNING_PROJECTION_EVIDENCE").map(PathBuf::from)
            .unwrap_or_else(||workspace.join(".validation/r9-20261015/planning/isolated-samples"));
        let evidence_base=create_confined_evidence_base(&workspace,&evidence_base).expect("workspace-confined evidence base");
        let evidence=evidence_base.join(fixture.file_name().expect("fixture identity"));fs::create_dir(&evidence).expect("fresh evidence directory");
        let mut config=OpenOptions::new().append(true).open(cluster.join("postgresql.conf")).expect("fresh fixture config");
        config.write_all(b"\n# R9 isolated planning test evidence only\nlogging_collector=on\nlog_destination='jsonlog'\nlog_directory='r9-planning-log'\nlog_filename='sample-%Y%m%d-%H%M%S.log'\nlog_rotation_age='1min'\nlog_rotation_size='4MB'\n").expect("isolated collector");config.sync_all().expect("fixture config flush");
        let auto_explain_available=runtime.join("lib/auto_explain.dll").is_file();
        eprintln!("planning-evidence directory={} auto_explain_dll={}",evidence.display(),auto_explain_available);
        Some(Self {cluster,evidence,auto_explain_available,samples:Vec::new()})
    }
    fn service(&mut self,mut client:Client,label:&str)->PostgresPlanningService {
        assert!(self.samples.len()<4 && !self.samples.iter().any(|sample|sample.label==label));
        let application_name=format!("r9-planning-{label}");
        client.query_one("SELECT set_config('application_name',$1,false)",&[&application_name]).expect("sample marker");
        let pid=client.query_one("SELECT pg_backend_pid()",&[]).expect("sample PID").get(0);
        // No logging or auto_explain is enabled on the service used for the 4999 seeds.
        client.batch_execute("SET log_parameter_max_length=0; SET log_parameter_max_length_on_error=0").expect("omit synthetic bind values");
        let auto_explain=if self.auto_explain_available {
            match client.batch_execute("LOAD 'auto_explain'; SET auto_explain.log_parameter_max_length=0;
                SET auto_explain.log_analyze=on; SET auto_explain.log_buffers=on; SET auto_explain.log_wal=on;
                SET auto_explain.log_timing=off; SET auto_explain.log_triggers=on;
                SET auto_explain.log_nested_statements=on; SET auto_explain.log_format='json';
                SET auto_explain.sample_rate=1; SET auto_explain.log_min_duration=0") {
                Ok(())=>"loaded; analyze,buffers,wal,triggers,nested; node timing off".into(),
                Err(error)=>format!("Unknown: bundled auto_explain could not load/configure: {error}"),
            }
        } else {"Unknown: prepared runtime has no lib/auto_explain.dll; not installed".into()};
        // A separate final statement avoids logging bootstrap/configuration traffic.
        client.batch_execute("SET log_min_duration_statement=0").expect("sample statement timing");
        self.samples.push(Sample {label:label.into(),application_name,pid,auto_explain,wall_ns:None,work:serde_json::Value::Null});
        PostgresPlanningService::new(client)
    }
    fn finish(&mut self,label:&str,wall_ns:u128) {self.samples.iter_mut().find(|sample|sample.label==label).expect("sample").wall_ns=Some(u64::try_from(wall_ns).expect("bounded wall clock"));}
    fn work(&mut self,label:&str,work:serde_json::Value) {self.samples.iter_mut().find(|sample|sample.label==label).expect("sample").work=work;}
    pub fn persist(&self) {
        assert_eq!(self.samples.len(),4,"only the four admitted final operations are sampled");
        self.persist_inner().expect("preserve bounded actual production logs after isolated PostgreSQL shutdown");
    }
    fn persist_inner(&self)->Result<(),Box<dyn std::error::Error>> {
        const MAX_BYTES:u64=32*1024*1024;
        let log_dir=self.cluster.join("r9-planning-log");
        let mut paths=fs::read_dir(&log_dir)?.map(|entry|entry.map(|entry|entry.path())).collect::<Result<Vec<_>,_>>()?;paths.sort();
        if paths.len()>16 {return Err("isolated log file count exceeded bound".into());}
        let mut bytes=0_u64;let mut files=Vec::new();let mut records=Vec::new();let mut parse_errors=Vec::new();
        for path in paths {
            let metadata=fs::symlink_metadata(&path)?;
            if !metadata.file_type().is_file() || metadata.file_type().is_symlink() {return Err("non-file in isolated log sink".into());}
            if !path.canonicalize()?.starts_with(&self.cluster) {return Err("isolated log escaped cluster".into());}
            let mut content=Vec::new();fs::File::open(&path)?.take(MAX_BYTES-bytes+1).read_to_end(&mut content)?;
            bytes+=content.len() as u64;if bytes>MAX_BYTES {return Err("isolated log byte bound exceeded".into());}
            let name=path.file_name().ok_or("log name")?;let destination=self.evidence.join(name);
            fs::write(&destination,&content)?;
            files.push(serde_json::json!({"source":path,"preserved":destination,"bytes":content.len()}));
            if path.extension().and_then(|extension|extension.to_str())!=Some("json") {continue;}
            for (line_no,line) in std::str::from_utf8(&content)?.lines().enumerate() {
                let record:serde_json::Value=match serde_json::from_str(line) {Ok(value)=>value,Err(error)=>{parse_errors.push(format!("{}:{}:{error}",path.display(),line_no+1));continue;}};
                let Some(sample)=self.samples.iter().find(|sample|record.get("pid").and_then(|v|v.as_i64())==Some(i64::from(sample.pid))
                    && record.get("application_name").and_then(|v|v.as_str())==Some(sample.application_name.as_str())) else {continue;};
                let message=record.get("message").and_then(|v|v.as_str()).unwrap_or("");
                let plan=message.split_once("plan:\n").and_then(|(_,json)|serde_json::from_str::<serde_json::Value>(json).ok());
                let duration_ms=message.strip_prefix("duration: ").and_then(|value|value.split_once(" ms")).and_then(|(number,_)|number.parse::<f64>().ok());
                let kind=if plan.is_some() {"plan; never sum with overlapping statement duration"}
                    else if message.contains(" parse ") {"protocol_parse"} else if message.contains(" bind ") {"protocol_bind"}
                    else if duration_ms.is_some() {"statement_duration"} else {"other"};
                let stage=stage(sample,message,record.get("context").and_then(|v|v.as_str()));
                records.push(serde_json::json!({"sample":sample.label,"pid":sample.pid,"source":destination,"line":line_no+1,
                    "stage":stage,"kind":kind,"server_duration_ms":duration_ms,"plan":plan,"raw":record}));
            }
        }
        let mut summaries=Vec::new();
        for sample in &self.samples {
            let own=records.iter().filter(|record|record["sample"]==sample.label).collect::<Vec<_>>();
            let plans=own.iter().filter(|record|!record["plan"].is_null()).count();
            let commits=own.iter().filter(|record|record["stage"]=="commit" && record["kind"]=="statement_duration").count();
            let mut phases:BTreeMap<String,(usize,f64)>=BTreeMap::new();
            for record in &own {
                if record["kind"]=="statement_duration" || record["kind"]=="protocol_parse" || record["kind"]=="protocol_bind" {
                    if let Some(ms)=record["server_duration_ms"].as_f64() {let phase=phases.entry(record["stage"].as_str().unwrap_or("unclassified").into()).or_default();phase.0+=1;phase.1+=ms;}
                }
            }
            summaries.push(serde_json::json!({"sample":sample.label,"records":own.len(),"plans":plans,"commits":commits,"protocol_inclusive_phase_counts_and_server_ms":phases,
                "status":if own.is_empty() || commits==0 {"Incomplete"} else if plans==0 {"Unknown: auto_explain plans missing"} else {"Captured; not a performance acceptance judgment"}}));
        }
        let manifest=serde_json::json!({"cluster":self.cluster,"evidence":self.evidence,"log_bytes":bytes,"files":files,"samples":self.samples,
            "summaries":summaries,"parse_errors":parse_errors,"records":records,
            "measurement_contract":"Exact production SQL and COMMIT timings; plans include actual rows/loops/buffers/WAL and trigger work. Nested plan durations overlap parent execution and must not be summed. Wall time includes observer overhead; serialization/round-trip CPU is not individually timed. No credentials or bound parameter values requested."});
        fs::write(self.evidence.join("manifest.json"),serde_json::to_vec_pretty(&manifest)?)?;
        if !parse_errors.is_empty() {return Err("isolated JSON log parse errors; raw evidence preserved".into());}
        for summary in &summaries {
            if summary["status"]=="Incomplete" {return Err("sample lacks statement/COMMIT evidence; raw logs preserved".into());}
        }
        Ok(())
    }
}
impl Drop for ProjectionDiagnostics {fn drop(&mut self) {if let Err(error)=self.persist_inner() {eprintln!("planning evidence preservation incomplete: {error}; destination={}",self.evidence.display());}}}
fn stage(sample:&Sample,message:&str,context:Option<&str>)->&'static str {
    let sql=message.split_ascii_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase();
    if context.is_some_and(|context|context.contains("guard_task_projection")) {return "item_trigger_nested";}
    if sql.contains("statement: commit") || sql.contains("execute ") && sql.ends_with(": commit") {return "commit";}
    if sql.contains("insert into yichen_planning.operations") || sql.contains("update yichen_planning.scope_state") {return "receipt_cursor_insert";}
    if sql.contains("insert into yichen_planning.items") || sql.contains("update yichen_planning.items") || sql.contains("delete from yichen_planning.items") {return "item_write_with_trigger";}
    if sample.label=="item" || sample.label=="page" {return "read";}
    if sql.contains("with task_projection as") {return "receipt_decoration";}
    if sql.contains("task_projection_guard") || sql.contains("from yichen_planning.operations") || sql.contains("scope_state") {return "scope_dedup_validation";}
    if sql.contains("yichen_planning.task_projection") || sql.contains("yichen_planning.task_completion_state") {return "projection_delta";}
    if sql.contains("yichen_planning.items") || sql.contains("ancestors as") {return "current_parent_validation";}
    "transaction_protocol_or_unclassified"
}

#[cfg(test)]
mod evidence_path_tests {
    use super::*;

    struct Fixture {root:PathBuf,workspace:PathBuf}
    impl Fixture {
        fn new()->Self {
            let repository=PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().expect("crates").parent().expect("repository").canonicalize().expect("repository");
            let base=create_confined_evidence_base(&repository,&repository.join(".validation/r9-20261015/planning/path-guard-tests")).expect("owned guard test base");
            let root=base.join(uuid::Uuid::new_v4().simple().to_string());
            fs::create_dir(&root).expect("unique guard fixture");
            let workspace=root.join("workspace");fs::create_dir(&workspace).expect("guard workspace");
            Self {root,workspace}
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            if std::thread::panicking() {eprintln!("evidence path fixture retained: {}",self.root.display());return;}
            fs::remove_dir_all(&self.root).expect("remove owned guard fixture");
        }
    }

    #[test]
    fn canonical_existing_and_missing_nested_evidence_paths_are_confined() {
        let fixture=Fixture::new();
        let requested=fixture.workspace.join("existing");fs::create_dir(&requested).expect("existing evidence");
        assert_eq!(create_confined_evidence_base(&fixture.workspace,&requested).expect("existing accepted"),requested.canonicalize().expect("canonical"));
        let nested=requested.join("new/nested");
        assert_eq!(create_confined_evidence_base(&fixture.workspace,&nested).expect("nested accepted"),nested.canonicalize().expect("created canonical"));
    }

    #[cfg(windows)]
    fn ordinary_windows_path(path:&Path)->PathBuf {
        let text=path.to_str().expect("ASCII guard fixture");
        PathBuf::from(text.strip_prefix(r"\\?\").expect("local-drive canonical Windows fixture"))
    }

    #[test]
    #[cfg(windows)]
    fn ordinary_and_verbatim_windows_evidence_paths_are_equivalent() {
        let fixture=Fixture::new();
        let ordinary=ordinary_windows_path(&fixture.workspace).join("ordinary/new");
        let resolved=create_confined_evidence_base(&fixture.workspace,&ordinary).expect("ordinary absolute path accepted");
        assert_eq!(resolved,ordinary.canonicalize().expect("ordinary canonical"));
        assert_eq!(create_confined_evidence_base(&fixture.workspace,&resolved).expect("verbatim accepted"),resolved);
    }

    #[test]
    fn sibling_relative_traversal_and_file_paths_fail_before_creating_descendants() {
        let fixture=Fixture::new();
        let sibling=fixture.root.join("workspace-sibling/new");
        let traversal=fixture.workspace.join("../traversal/new");
        for path in [&sibling,&traversal,&PathBuf::from("relative-evidence/new")] {
            assert!(create_confined_evidence_base(&fixture.workspace,path).is_err(),"rejected {}",path.display());
        }
        assert!(!fixture.root.join("workspace-sibling").exists());
        assert!(!fixture.root.join("traversal").exists());
        let file=fixture.workspace.join("file");fs::write(&file,b"fixture").expect("owned file");
        assert!(create_confined_evidence_base(&fixture.workspace,&file.join("new")).is_err());
        assert_eq!(fs::read(&file).expect("file unchanged"),b"fixture");
    }

    #[test]
    #[cfg(any(windows,unix))]
    fn interior_redirection_is_rejected_for_inside_and_outside_targets() {
        let fixture=Fixture::new();
        for target in [fixture.workspace.join("target"),fixture.root.join("outside")] {
            fs::create_dir(&target).expect("owned redirection target");
            fs::create_dir(target.join("existing")).expect("owned nested target");
            let link=fixture.workspace.join("link");
            #[cfg(windows)]
            {
                let result=std::process::Command::new("cmd.exe").args(["/d","/c","mklink","/J"])
                    .arg(ordinary_windows_path(&link)).arg(ordinary_windows_path(&target)).output().expect("junction fixture helper");
                assert!(result.status.success(),"junction fixture: {}",String::from_utf8_lossy(&result.stderr));
            }
            #[cfg(unix)]
            std::os::unix::fs::symlink(&target,&link).expect("symlink fixture");
            assert!(create_confined_evidence_base(&fixture.workspace,&link.join("new/nested")).is_err());
            assert!(create_confined_evidence_base(&fixture.workspace,&link.join("existing/new")).is_err());
            assert!(!target.join("new").exists(),"guard never writes through redirection");
            assert!(!target.join("existing/new").exists(),"existing descendants do not hide redirection");
            #[cfg(windows)]
            fs::remove_dir(&link).expect("remove owned junction only");
            #[cfg(unix)]
            fs::remove_file(&link).expect("remove owned symlink only");
        }
    }
}
