from __future__ import annotations

from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[2]
UI = ROOT / "core/beichen_hub/native_ui"
FIXTURE = ROOT / "tests/fixtures/xingshi_manual_ui_fixture.js"

HARNESS = r"""
const assert = require('node:assert/strict');
const events = new Map(), timers = new Map(), elements = new Map(), buttons = new Map(), rows = new Map(), followupButtons = new Map();
let nextTimer = 0, refresh, renders = 0, stateWrites = 0, details = null;
const window = {parent: {}, addEventListener(name, callback) {events.set(name, callback)},
  removeEventListener(name, callback) {if(events.get(name)===callback)events.delete(name)},
  scrollY:0,scrollTo({top}){this.scrollY=top}};
const document = {hidden:false,activeElement:null,addEventListener(name,callback){events.set('document:'+name,callback)},
  removeEventListener(name,callback){if(events.get('document:'+name)===callback)events.delete('document:'+name)}};
const embedded = true;
let xingshiFormalDisplayScope = {person_id:'fixture-owner', personal_workspace_id:'fixture-workspace', identity_epoch:1, worker_generation:1};
const element = () => ({textContent:'', checked:false, disabled:false,focus(){document.activeElement=this}});
const runDetails = html => [...html.matchAll(/<details class="xingshiManualRunDetails" data-manual-run-details="([^"]+)"[^>]*>/g)].map(match=>{
  const runId=match[1],detail={dataset:{manualRunDetails:runId}};
  const pattern=new RegExp(`<details class="xingshiManualRunDetails" data-manual-run-details="${runId}"[^>]*>`);
  Object.defineProperty(detail,'open',{get:()=>/\sopen(?:\s|>|=)/.test(app._html.match(pattern)?.[0]||''),
    set(value){app._html=app._html.replace(pattern,text=>text.replace(/\sopen(?:="")?/g,'').replace('>',`${value?' open':''}>`))}});
  return detail;
});
const app = {_html:'', querySelectorAll(selector) {
  if(selector==='[data-manual-run-details]')return runDetails(this._html);
  if(selector==='[data-manual-followup-retry]') {
    followupButtons.clear();
    for(const match of this._html.matchAll(/<button[^>]*data-manual-followup-retry="([^"]+)"[^>]*>([^<]*)<\/button>/g)) {
      followupButtons.set(match[1],{...element(),disabled:match[0].includes(' disabled'),
        textContent:match[2],dataset:{manualFollowupRetry:match[1]}});
    }
    return [...followupButtons.values()];
  }
  return [...buttons.values()];
},querySelector(selector){
  const kind=/\[data-manual-start="([^"]+)"\]/.exec(selector)?.[1];if(kind)return buttons.get(kind)||null;
  const row=/\[data-manual-row="([^"]+)"\]/.exec(selector)?.[1];if(row)return rows.get(row)||null;
  if(selector==='.xingshiManualDetails')return details;
  return selector.startsWith('#')?elements.get(selector.slice(1))||null:null;
}};
Object.defineProperty(app, 'innerHTML', {get(){return this._html},set(html){
  this._html=html;renders+=1;buttons.clear();elements.clear();rows.clear();
  details=html.includes('class="xingshiManualDetails"')?{open:/class="xingshiManualDetails"\s+open/.test(html)}:null;
  for(const match of html.matchAll(/<button[^>]*data-manual-start="([^"]+)"[^>]*>([^<]*)<\/button>/g)) {
    const kind=match[1],button={...element(),dataset:{manualStart:kind}};
    let disabled=match[0].includes(' disabled'),label=match[2];
    const pattern=new RegExp(`<button[^>]*data-manual-start="${kind}"[^>]*>[^<]*<\\/button>`);
    Object.defineProperty(button,'disabled',{get:()=>disabled,set(value){disabled=value;
      app._html=app._html.replace(pattern,text=>text.replace(/ disabled/g,'').replace('>',`${value?' disabled':''}>`))}});
    Object.defineProperty(button,'textContent',{get:()=>label,set(value){label=value;
      app._html=app._html.replace(pattern,text=>text.replace(/>[^<]*<\/button>/,`>${value}</button>`))}});
    buttons.set(kind,button);
  }
  for(const match of html.matchAll(/<li class="xingshiManualRow" data-manual-row="([^"]+)">[\s\S]*?<\/li>/g)) {
    const kind=match[1],pattern=new RegExp(`<li class="xingshiManualRow" data-manual-row="${kind}">[\\s\\S]*?<\\/li>`);
    const part=(prefix,suffix)=>Object.defineProperty({},'innerHTML',{
      get(){return new RegExp(prefix+'([\\s\\S]*)'+suffix).exec(app._html.match(pattern)?.[0]||'')?.[1]||''},
      set(value){stateWrites+=1;app._html=app._html.replace(pattern,text=>text.replace(new RegExp('('+prefix+')[\\s\\S]*('+suffix+')'),(_,before,after)=>before+value+after))}
    });
    const identity=part('<div class="xingshiManualIdentity">','</div><div class="xingshiManualState">');
    const state=part('<div class="xingshiManualState">','</div><button class="xingshiManualStart"');
    state.querySelector=selector=>runDetails(state.innerHTML).find(detail=>!selector.endsWith('[open]')||detail.open)||null;
    rows.set(kind,{querySelector:selector=>selector==='.xingshiManualIdentity'?identity:state});
  }
  const backup=Object.defineProperty(element(),'innerHTML',{get:()=>'',set(value){
    app._html=app._html.replace(/(<div class="sectionBody" id="xingshiManualBackupState">)[\s\S]*(<\/div><\/section><\/div>)$/,(_,before,after)=>before+value+after)}});
  elements.set('xingshiManualBackupState',backup);
  const input=element();input.id='xingshiManualAutomation';input.checked=/id="xingshiManualAutomation"[^>]* checked/.test(html);
  input.disabled=/id="xingshiManualAutomation"[^>]* disabled/.test(html);elements.set('xingshiManualAutomation',input);
}});
const byId = id => {if(!elements.has(id))elements.set(id,element());return elements.get(id)};
const escapeHtml = value => String(value??'').replace(/[&<>"]/g,ch=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;'})[ch]);
const refreshToolbarMarkup = () => '<button id="refreshFixture">Refresh</button>';
const v3Href = view => '?view='+view;
const mountV3PageFrame = () => {};
const createRefreshController = options => ({bind(){refresh=options.refresh}});
const renderXingshiDesktopHostRequired = () => {throw new Error('unexpected missing desktop')};
const xingshiFormalWaitForReady = async () => 'fixture';
const console = {debug(){}};
const setTimeout = callback => {const id=++nextTimer;timers.set(id,callback);return id};
const clearTimeout = id => timers.delete(id);
let fixture = createXingshiManualFixture('all_ready');
Date.now = () => fixture.now;
const xingshiFormalHostRequest = (action,payload) => fixture.hostRequest(action,payload);
const click = kind => buttons.get(kind).onclick();
const runOneTimer = async () => {const [id,callback]=timers.entries().next().value;timers.delete(id);await callback()};
const installCancelFixture = (options={}) => {
  const original=fixture.hostRequest;
  fixture.hostRequest=async(action,payload)=>{
    if(action!=='cancel')return original(action,payload);
    fixture.calls.push({action,payload:structuredClone(payload)});
    const task=fixture.tasks.find(task=>task.active_run?.job_id===payload.job_id),run=task?.active_run;
    assert.ok(run);assert.equal(payload.expected_revision,run.job_revision);
    run.job_revision+=1;
    if(!options.leaveRunning)Object.assign(run,{job_state:options.terminal?'cancelled':'cancel_requested',
      in_flight:!options.terminal,error_code:'xingshi.formal.cancel.user'});
    if(options.terminal) {
      if(!run.completion_confirmed)run.status='cancelled';
      Object.assign(task,{active_run:null,last_attempt:run,can_start:!run.completion_confirmed,
        disabled_reason:run.completion_confirmed?'interval_too_short':null});
    }
    if(options.loseResponse)throw new Error('response_lost');
    return {job_id:run.job_id,state:run.job_state,revision:run.job_revision};
  };
};
"""


def run_node(body: str) -> None:
    result = subprocess.run(
        ["node", "-"],
        input=FIXTURE.read_text(encoding="utf-8") + HARNESS
        + (UI / "xingshi-manual.js").read_text(encoding="utf-8")
        + "\n(async()=>{\n" + body + "\n})().catch(error=>{process.stderr.write(error.stack);process.exitCode=1});\n",
        encoding="utf-8", capture_output=True, timeout=30,
    )
    assert result.returncode == 0, result.stderr


def test_obsolete_discovery_failure_cannot_replace_successful_manual_refresh() -> None:
    run_node(r"""
await loadXingshiManualOverview();
fixture.now += 16000;
const original = fixture.hostRequest;
let rejectOld;
fixture.hostRequest = (action,payload) => {
  fixture.hostRequest = original;
  return new Promise((_,reject) => {rejectOld=reject});
};
const oldPoll = runOneTimer();
await refresh();
rejectOld(new Error('late failed observation'));
await oldPoll;
assert.doesNotMatch(app.innerHTML,/整理状态暂不可用|状态连接暂时中断/);
assert.equal(buttons.get('daily_event').disabled,false);
events.get('pagehide')();
""")


def test_visibility_reschedule_does_not_overlap_discovery_requests() -> None:
    run_node(r"""
await loadXingshiManualOverview();
fixture.now += 16000;
const original = fixture.hostRequest;
let finish;
fixture.hostRequest = (action,payload) => {
  fixture.hostRequest = original;
  return new Promise(resolve => {finish=()=>resolve(original(action,payload))});
};
const oldPoll = runOneTimer();
events.get('document:visibilitychange')();
assert.equal(timers.size,0,'do not schedule another observer while a poll is pending');
finish();
await oldPoll;
assert.equal(timers.size,1);
events.get('pagehide')();
""")


def test_overview_cannot_regress_an_already_confirmed_run_revision() -> None:
    run_node(r"""
const run = fixture.makeRun(1);
run.job_revision = 5;
run.phase_attempt = 2;
Object.assign(fixture.tasks[1],{active_run:run,last_attempt:run,can_start:false,disabled_reason:'in_flight'});
await loadXingshiManualOverview();
assert.match(app.innerHTML,/2 次/);
run.job_revision = 3;
run.phase_attempt = 1;
await refresh();
assert.match(app.innerHTML,/2 次/);
assert.doesNotMatch(app.innerHTML,/1 次/);
events.get('pagehide')();
""")


def test_manual_display_does_not_promote_progress_or_model_terminal_to_completion() -> None:
    run_node(r"""
const run=fixture.makeRun(0);
run.progress={completed_units:100,total_units:100};
assert.equal(xingshiManualRunPresentation(run).progress,null);
assert.notEqual(xingshiManualRunPresentation(run).text,'已整理并保存');
run.job_state='succeeded';
assert.match(xingshiManualRunPresentation(run).text,/结果待确认/);
const confirmed={...run,status:'completed_noop',completion_confirmed:true,completed_at_unix_ms:fixture.now,source_cutoff_unix_ms:fixture.now,in_flight:false};
assert.equal(xingshiManualRunPresentation(confirmed).text,'已整理并保存');
assert.equal(validateXingshiManualRun(confirmed),confirmed);
assert.throws(()=>validateXingshiManualRun({...confirmed,completed_at_unix_ms:null}));
const backup={...confirmed,task_kind:'monthly_backup',source_cutoff_unix_ms:null};
assert.equal(validateXingshiManualRun(backup),backup);
assert.equal(xingshiManualRunPresentation(backup).text,'备份已完成');
const row=fixture.tasks[0];row.last_completed_at_unix_ms=fixture.now-30*3600000;row.last_completed_cutoff_unix_ms=1234;
xingshiManualSettleRow(row,fixture.makeRun(0,'failed'),fixture.now);
assert.equal(row.last_completed_cutoff_unix_ms,1234);
assert.equal(row.last_completed_at_unix_ms,fixture.now-30*3600000);
assert.equal(row.can_start,true);
""")


def test_manual_readiness_names_the_observed_cause_without_locking_other_task_kinds() -> None:
    run_node(r"""
assert.match(xingshiManualReadinessReason(null,'daily_event'),/未能核对/);
for (const [field,reason] of [['postgres_ready','数据库'],['runtime_ready','流程'],
  ['worker_alive','执行器'],['scheduler_alive','调度器'],['beichen_analysis_ready','模型']]) {
  assert.ok(xingshiManualReadinessReason({[field]:false},'daily_event').includes(reason));
}
assert.equal(xingshiManualReadinessReason({backup_ready:true,beichen_analysis_ready:false},'monthly_backup'),null);
assert.equal(xingshiManualReadinessReason({analysis_tasks_ready:true,running_runs:1},'daily_event'),null);
assert.match(xingshiManualReadinessReason({analysis_tasks_ready:true,worker_alive:false},'daily_event'),/执行器/);
assert.match(xingshiManualReadinessReason({},'daily_event'),/尚未确认/);
fixture.health={analysis_tasks_ready:false,backup_ready:true,beichen_analysis_ready:false,worker_alive:true};
await loadXingshiManualOverview();
assert.ok(app.innerHTML.includes('整理模型尚未就绪'));
assert.equal(buttons.get('daily_event').disabled,true);
assert.equal(buttons.get('monthly_backup').disabled,false);
events.get('pagehide')();
""")


def test_first_memory_boundary_blocks_only_weekly_and_monthly_and_survives_progress() -> None:
    run_node(r"""
const weekly=fixture.tasks[3],monthly=fixture.tasks[4];
Object.assign(weekly,{can_start:false,disabled_reason:'no_memory_yet',earliest_available_at_unix_ms:null});
Object.assign(monthly,{can_start:false,disabled_reason:'before_first_memory_period',
  earliest_available_at_unix_ms:Date.parse('2026-11-01T00:00:00+08:00')});
xingshiManualSettleRow(weekly,fixture.makeRun(3,'failed'),fixture.now);
xingshiManualSettleRow(monthly,fixture.makeRun(4,'failed'),fixture.now);
assert.equal(weekly.disabled_reason,'no_memory_yet');assert.equal(weekly.can_start,false);
assert.equal(monthly.disabled_reason,'before_first_memory_period');assert.equal(monthly.can_start,false);
assert.match(xingshiManualReason(weekly),/尚无记忆/);
assert.ok(xingshiManualReason(monthly,'Asia/Hong_Kong').includes(
  xingshiManualTimestamp(monthly.earliest_available_at_unix_ms,'Asia/Hong_Kong')));
assert.notEqual(xingshiManualReason(monthly,'Asia/Hong_Kong'),xingshiManualReason(monthly,'America/Los_Angeles'));
await loadXingshiManualOverview();
assert.equal(buttons.get('weekly_journal').disabled,true);
assert.equal(buttons.get('monthly_journal').disabled,true);
assert.equal(buttons.get('yearly_journal').disabled,false);
assert.equal(buttons.get('daily_event').disabled,false);
await click('weekly_journal');await click('monthly_journal');
assert.equal(fixture.calls.some(call=>call.action==='run_once'),false);
const completed={...fixture.makeRun(3,'succeeded',true),period_key:weekly.period_key};
xingshiManualSettleRow(weekly,completed,fixture.now);
assert.equal(weekly.disabled_reason,'period_completed');assert.equal(weekly.can_start,false);
events.get('pagehide')();
""")


def test_first_memory_boundary_is_refreshed_from_host_not_recalculated_by_ui() -> None:
    run_node(r"""
const weekly=fixture.tasks[3];
Object.assign(weekly,{can_start:false,disabled_reason:'no_memory_yet',earliest_available_at_unix_ms:null});
await loadXingshiManualOverview();assert.equal(buttons.get('weekly_journal').disabled,true);
Object.assign(weekly,{can_start:true,disabled_reason:null,earliest_available_at_unix_ms:fixture.now-1});
await refresh();assert.equal(buttons.get('weekly_journal').disabled,false);
assert.equal(fixture.calls.some(call=>call.action==='run_once'),false);
for(const reason of ['no_memory_yet','before_first_memory_period','period_not_closed']) {
  assert.match(xingshiManualAdmissionMessage(new Error('xingshi.manual.'+reason)),/本次未建立/);
}
events.get('pagehide')();
""")


def test_first_memory_status_accepts_only_consistent_period_metadata() -> None:
    run_node(r"""
const snapshot={kind:'overview',schema_version:1,observed_at_unix_ms:fixture.now,
  timezone_name:'Asia/Hong_Kong',tasks:structuredClone(fixture.tasks)};
Object.assign(snapshot.tasks[3],{can_start:false,disabled_reason:'no_memory_yet',earliest_available_at_unix_ms:null});
Object.assign(snapshot.tasks[4],{can_start:false,disabled_reason:'before_first_memory_period',earliest_available_at_unix_ms:fixture.now+1});
assert.equal(validateXingshiManualSnapshot(snapshot),snapshot);
for(const value of [0,-1,1.5,'123',Number.MAX_SAFE_INTEGER+1,null]) {
  const invalid=structuredClone(snapshot);invalid.tasks[4].earliest_available_at_unix_ms=value;
  assert.throws(()=>validateXingshiManualSnapshot(invalid));
}
const misplaced=structuredClone(snapshot);
Object.assign(misplaced.tasks[5],{can_start:false,disabled_reason:'no_memory_yet'});
assert.throws(()=>validateXingshiManualSnapshot(misplaced));
const contradictory=structuredClone(snapshot);contradictory.tasks[3].earliest_available_at_unix_ms=fixture.now;
assert.throws(()=>validateXingshiManualSnapshot(contradictory));
""")


def test_manual_backend_rejection_is_not_an_unknown_submission_and_runtime_denial_is_not_cleared_by_progress() -> None:
    run_node(r"""
await loadXingshiManualOverview();
const original=fixture.hostRequest;
fixture.hostRequest=(action,payload)=>action==='run_once'
  ? Promise.reject(new Error('xingshi.manual.interval_too_short')) : original(action,payload);
await click('daily_event');
assert.ok(app.innerHTML.includes('本次未建立任务'));
assert.equal(app.innerHTML.includes('提交结果尚未确认'),false);
assert.equal(xingshiManualAdmissionMessage(new Error('response_lost')),null);
assert.equal(xingshiManualAdmissionMessage(new Error('xingshi.formal_period_claim_failed')),null);
const row={...fixture.tasks[1],can_start:false,disabled_reason:'model_not_ready'};
xingshiManualSettleRow(row,fixture.makeRun(1,'failed'),fixture.now);
assert.equal(row.can_start,false);assert.equal(row.disabled_reason,'model_not_ready');
const snapshot={kind:'overview',schema_version:1,observed_at_unix_ms:fixture.now,timezone_name:'Asia/Hong_Kong',tasks:structuredClone(fixture.tasks)};
Object.assign(snapshot.tasks[1],{can_start:false,disabled_reason:'scheduler_not_ready'});
assert.equal(validateXingshiManualSnapshot(snapshot),snapshot);
events.get('pagehide')();
""")


def test_manual_entries_read_once_dispatch_existing_task_and_reject_double_click() -> None:
    run_node(r"""
await loadXingshiManualOverview();
assert.equal(buttons.size,7);assert.equal((app.innerHTML.match(/class="xingshiManualRow"/g)||[]).length,6);
assert.equal(fixture.calls.filter(call=>call.action==='manual_status'&&!call.payload.run_id).length,1);
assert.equal(timers.size,1,'visible idle page keeps a lightweight discovery timer');
const first=buttons.get('daily_event');await Promise.all([first.onclick(),first.onclick()]);
assert.equal(fixture.calls.filter(call=>call.action==='run_once').length,1);
for(const kind of XINGSHI_MANUAL_CHAINS.slice(1).map(chain=>chain.kind))await click(kind);
await click('monthly_backup');
const requests=fixture.calls.filter(call=>call.action==='run_once').map(call=>call.payload);
assert.equal(requests.length,7);
assert.equal(requests.find(request=>request.task_kind==='yearly_journal').period_key,'2026');
assert.equal(requests.find(request=>request.task_kind==='monthly_backup').period_key,'2026-10');
const before=fixture.calls.filter(call=>call.action==='manual_status'&&!call.payload.run_id).length;
const renderCount=renders,button=buttons.get('daily_event');details.open=true;button.focus();window.scrollY=630;
await runOneTimer();
assert.equal(renders,renderCount,'progress must not rebuild the page');
assert.equal(details.open,true);assert.equal(document.activeElement,button);assert.equal(window.scrollY,630);
assert.equal(fixture.calls.filter(call=>call.action==='manual_status'&&!call.payload.run_id).length,before);
document.hidden=true;events.get('document:visibilitychange')();assert.equal(timers.size,0);
document.hidden=false;events.get('document:visibilitychange')();assert.equal(timers.size,1);
assert.equal(fixture.calls.filter(call=>call.action==='manual_status'&&!call.payload.run_id).length,before);
events.get('pagehide')();
assert.equal(timers.size,0);assert.equal(fixture.calls.some(call=>call.action==='cancel'),false);
""")


def test_yearly_legacy_single_run_receipt_locks_the_effective_current_year() -> None:
    run_node(r"""
const row=fixture.tasks[5];
const legacy={...fixture.makeRun(5,'succeeded',true),period_key:'2025',effective_period_key:'2026'};
assert.equal(validateXingshiManualRun(legacy),legacy);
assert.throws(()=>validateXingshiManualRun({...legacy,effective_period_key:undefined}));
xingshiManualSettleRow(row,legacy,fixture.now);
assert.equal(row.completed_this_period,true);
assert.equal(row.can_start,false);
assert.equal(row.disabled_reason,'period_completed');
assert.match(xingshiManualPeriodLabel('yearly_journal','2026'),/2026年年记.*2025年/);
const next={...row,period_key:'2027',completed_this_period:false,can_start:true,disabled_reason:null};
xingshiManualSettleRow(next,legacy,fixture.now);
assert.equal(next.can_start,true);
""")


def test_manual_read_and_start_responses_never_update_replaced_rows_or_restore_stale_snapshot() -> None:
    run_node(r"""
await loadXingshiManualOverview();
const original=fixture.hostRequest;let releaseOverview;
fixture.hostRequest=(action,payload)=>{
  if(action==='manual_status'&&!payload.run_id&&releaseOverview===undefined){
    const response=structuredClone({kind:'overview',schema_version:1,observed_at_unix_ms:fixture.now,timezone_name:'Asia/Hong_Kong',tasks:fixture.tasks});
    return new Promise(resolve=>{releaseOverview=()=>resolve(response)});
  }return original(action,payload);
};
const refreshing=refresh();await click('daily_event');releaseOverview();await refreshing;
assert.equal(buttons.get('daily_event').disabled,false);assert.equal(buttons.get('daily_event').textContent,'取消整理');
assert.ok(app.innerHTML.includes('等待后台执行'));
assert.equal(fixture.calls.filter(call=>call.action==='run_once').length,1);
events.get('pagehide')();
fixture=createXingshiManualFixture('all_ready');await loadXingshiManualOverview();
const statusHost=fixture.hostRequest;let releaseRun;
fixture.hostRequest=(action,payload)=>{
  if(action==='manual_status'&&payload.run_id&&!releaseRun)return new Promise(resolve=>{releaseRun=resolve});
  return statusHost(action,payload);
};
const starting=click('daily_event');while(!releaseRun)await Promise.resolve();
await refresh();
releaseRun({kind:'run',schema_version:1,observed_at_unix_ms:fixture.now,timezone_name:'Asia/Hong_Kong',
  run:{...fixture.tasks[0].active_run,status:'completed_noop',job_state:'succeeded',in_flight:false,
    completion_confirmed:true,completed_at_unix_ms:fixture.now,source_cutoff_unix_ms:fixture.now}});
await starting;
assert.ok(app.innerHTML.includes('已整理并保存'));assert.ok(app.innerHTML.includes('间隔太短'));
assert.equal(buttons.get('daily_event').disabled,true);assert.equal(timers.size,1,'completion keeps discovery but not a run subscription');
""")


def test_manual_unknown_intent_uses_click_snapshot_not_older_entry_time() -> None:
    run_node(r"""
await loadXingshiManualOverview();fixture.now+=3600000;
fixture.tasks[0].last_attempt={...fixture.makeRun(0,'failed'),created_at_unix_ms:fixture.now-1};
const original=fixture.hostRequest;
fixture.hostRequest=(action,payload)=>action==='run_once'?Promise.reject(new Error('response_lost')):original(action,payload);
await click('daily_event');await refresh();
assert.ok(app.innerHTML.includes('提交结果尚未确认'),'earlier attempt cannot reconcile a newer unknown submission');
assert.equal(buttons.get('daily_event').disabled,true);
""")


def test_accepted_duplicate_with_temporarily_unreadable_status_keeps_its_exact_identity() -> None:
    run_node(r"""
await loadXingshiManualOverview();
const original=fixture.hostRequest;
let failStatus=false;
fixture.hostRequest=(action,payload)=>{
  if(action==='manual_status'&&payload.run_id&&failStatus)
    return Promise.reject(new Error('xingshi.manual.runtime_not_ready'));
  return original(action,payload);
};
for(const index of [0,6]) {
  const kind=fixture.tasks[index].task_kind;
  fixture.tasks[index].active_run=fixture.makeRun(index);
  fixture.tasks[index].last_attempt=fixture.tasks[index].active_run;
  failStatus=true;await click(kind);
  assert.ok(app.innerHTML.includes('任务已建立，正在核对进度'));
  assert.equal(app.innerHTML.includes('提交结果尚未确认'),false);
  assert.equal(app.innerHTML.includes('本次未建立任务'),false);
  assert.equal(buttons.get(kind).disabled,true);
  failStatus=false;fixture.now+=2000;await runOneTimer();
  assert.equal(app.innerHTML.includes('任务已建立，正在核对进度'),false);
  assert.equal(app.innerHTML.includes('进度暂不可读'),false);
}
assert.equal(fixture.calls.filter(call=>call.action==='run_once').length,2);
""")


def test_passive_overview_recovery_removes_page_error_without_rebuilding_every_poll() -> None:
    run_node(r"""
await loadXingshiManualOverview();
fixture.mode='reading_failure';await refresh();
assert.match(app.innerHTML,/<p class="xingshiManualError" role="alert">未能核对整理状态，暂不建立任务/);
assert.doesNotMatch(app.innerHTML,/class="xingshiManualWaiting"/);
fixture.mode='all_ready';fixture.now+=60000;
const failedRenders=renders;await runOneTimer();
assert.equal(app.innerHTML.includes('未能核对整理状态，暂不建立任务'),false);
assert.equal(buttons.get('daily_event').disabled,false);
assert.equal(renders,failedRenders+1);
fixture.now+=15000;await runOneTimer();
assert.equal(renders,failedRenders+1,'ordinary successful polling still patches rows');
assert.equal(fixture.calls.some(call=>call.action==='run_once'),false);
""")


def test_transient_overview_notice_recovers_without_manual_refresh_or_new_task() -> None:
    run_node(r"""
for(const [code, message] of [
  ['xingshi.formal.diagnostics_not_bound','整理状态暂未就绪，页面会自动重试'],
  ['xingshi.formal.storage_busy','星识数据库正忙，暂不能核对整理状态。页面会自动重试'],
]) {
  fixture=createXingshiManualFixture('all_ready');
  const cutoff=fixture.now-3600000;
  fixture.tasks[0].last_completed_cutoff_unix_ms=cutoff;
  const last=`上次整理时间截至 ${xingshiManualTimestamp(cutoff,'Asia/Hong_Kong')}`;
  await loadXingshiManualOverview();
  const original=fixture.hostRequest;
  let waiting=true, blockedReads=0;
  fixture.hostRequest=(action,payload)=>{
    if(action==='manual_status'&&waiting) {
      blockedReads+=1;
      return Promise.reject(Object.assign(new Error(code),{code}));
    }
    return original(action,payload);
  };
  const notice=`<p class="xingshiManualWaiting" role="status">${message}`;
  await refresh();
  assert.ok(app.innerHTML.includes(notice));
  assert.ok(app.innerHTML.includes(last));
  assert.doesNotMatch(app.innerHTML,/class="xingshiManualError"|请刷新状态后重试/);
  assert.equal([...buttons.values()].every(button=>button.disabled),true);
  await click('daily_event');
  const waitingRenders=renders;
  fixture.now+=15000;await runOneTimer();
  assert.equal(blockedReads,2);
  assert.equal(renders,waitingRenders,'failed discovery does not rebuild the page');
  assert.ok(app.innerHTML.includes(notice));
  assert.ok(app.innerHTML.includes(last));
  waiting=false;fixture.now+=30000;await runOneTimer();
  assert.doesNotMatch(app.innerHTML,/class="xingshiManualWaiting"/);
  assert.ok(app.innerHTML.includes(last));
  assert.equal(renders,waitingRenders+1);
  assert.equal(buttons.get('daily_event').disabled,false);
  assert.ok(fixture.calls.every(call=>['manual_status','settings_get','health'].includes(call.action)));
  events.get('pagehide')();
}
""")


def test_transient_overview_codes_do_not_downgrade_uncertain_write_alerts() -> None:
    run_node(r"""
await loadXingshiManualOverview();
const original=fixture.hostRequest;
let sends=0;
fixture.hostRequest=(action,payload)=>{
  if(action==='run_once') {
    sends+=1;
    return Promise.reject(Object.assign(new Error('xingshi.formal.storage_busy'),{code:'xingshi.formal.storage_busy'}));
  }
  return original(action,payload);
};
await click('daily_event');
assert.match(app.innerHTML,/<p class="xingshiManualError" role="alert">提交结果尚未确认/);
assert.doesNotMatch(app.innerHTML,/class="xingshiManualWaiting"/);
assert.equal(buttons.get('daily_event').disabled,true);
await click('daily_event');
fixture.now+=15000;await runOneTimer();
assert.equal(sends,1);
assert.match(app.innerHTML,/<p class="xingshiManualError" role="alert">提交结果尚未确认/);
events.get('pagehide')();
""")


def test_manual_historical_success_is_kept_when_latest_generation_is_pending_or_failed() -> None:
    run_node(r"""
for(const state of ['queued','failed']) {
  fixture=createXingshiManualFixture('all_ready');
  const successTime=fixture.now-30*3600000,cutoff=successTime-3600000;
  Object.assign(fixture.tasks[0],{last_completed_at_unix_ms:successTime,last_completed_cutoff_unix_ms:cutoff,
    last_attempt:{...fixture.makeRun(0,state),run_id:'xrun_new_generation'}});
  if(state==='queued')Object.assign(fixture.tasks[0],{active_run:fixture.tasks[0].last_attempt,can_start:false,disabled_reason:'in_flight'});
  await loadXingshiManualOverview();
  assert.ok(app.innerHTML.includes(xingshiManualTimestamp(cutoff,'Asia/Hong_Kong')));
  assert.equal(app.innerHTML.includes('未能核对整理状态'),false);
  assert.equal(buttons.get('daily_event').disabled,false);
  assert.equal(buttons.get('daily_event').textContent,state==='queued'?'取消整理':'重新整理');
  events.get('pagehide')();
}
""")


def test_manual_click_uses_one_authoritative_admission_not_a_second_display_gate() -> None:
    run_node(r"""
await loadXingshiManualOverview();
Object.assign(fixture.tasks[0],{can_start:false,disabled_reason:'interval_too_short'});
await click('daily_event');
assert.equal(fixture.calls.filter(call=>call.action==='run_once').length,1);
assert.equal(fixture.calls.filter(call=>call.action==='manual_status'&&!call.payload.run_id).length,1);
assert.ok(app.innerHTML.includes('本次未建立任务'));
""")


def test_lost_submission_response_is_reconciled_to_original_run_and_page_leave_does_not_cancel() -> None:
    run_node(r"""
await loadXingshiManualOverview();fixture.loseSubmissionResponse=true;
await click('daily_event');
assert.ok(app.innerHTML.includes('提交结果尚未确认'));
assert.equal(fixture.calls.filter(call=>call.action==='run_once').length,1);
await refresh();
assert.ok(app.innerHTML.includes('等待后台执行'));
assert.equal(app.innerHTML.includes('提交结果尚未确认'),false);
events.get('pagehide')();
await loadXingshiManualOverview();
assert.equal(fixture.calls.filter(call=>call.action==='run_once').length,1);
assert.ok(app.innerHTML.includes('等待后台执行'));
events.get('pagehide')();
assert.equal(fixture.calls.some(call=>call.action==='cancel'),false);
""")


def test_manual_read_failure_and_scope_change_stop_display_not_background_task() -> None:
    run_node(r"""
fixture=createXingshiManualFixture('reading_failure');await loadXingshiManualOverview();
assert.ok(app.innerHTML.includes('未能核对整理状态'));
assert.equal([...buttons.values()].every(button=>button.disabled),true);assert.equal(timers.size,1);
fixture=createXingshiManualFixture('all_ready');await loadXingshiManualOverview();await click('daily_event');
const original=fixture.tasks[0].active_run.run_id;
xingshiFormalDisplayScope={...xingshiFormalDisplayScope,person_id:'other-owner',identity_epoch:2};
events.get('xingshi-formal-display-scope')();
assert.equal(timers.size,0);assert.equal(fixture.tasks[0].active_run.run_id,original);
assert.ok(app.innerHTML.includes('身份或后台实例已经变化'));
assert.equal(fixture.calls.some(call=>call.action==='cancel'),false);
""")


def test_manual_auto_toggle_only_updates_existing_settings_with_readback() -> None:
    run_node(r"""
await loadXingshiManualOverview();
const input=byId('xingshiManualAutomation');input.checked=true;await input.onchange({target:input});
assert.deepEqual(fixture.calls.filter(call=>call.action==='settings_update').map(call=>call.payload),
  [{enabled:true,timezone_name:'Asia/Hong_Kong',expected_revision:1}]);
assert.equal(fixture.settings.revision,2);assert.equal(byId('xingshiManualAutomation').checked,true);
assert.equal(fixture.calls.some(call=>call.action==='run_once'),false);
""")


def test_manual_assets_are_registered_and_original_scheduler_is_not_called_by_the_view() -> None:
    from core.beichen_hub import native_frontend

    source = (UI / "xingshi-manual.js").read_text(encoding="utf-8")
    assert source in native_frontend._PAGE_TEMPLATE
    assert (UI / "xingshi-manual.css").read_text(encoding="utf-8") in native_frontend._PAGE_TEMPLATE
    assert 'return loadXingshiManualOverview();' in (UI / "xingshi-canvas.js").read_text(encoding="utf-8")
    assert 'xingshiFormalHostRequest("cancel", { job_id: run.job_id, expected_revision: run.job_revision })' in source
    assert 'setInterval' not in source
    assert 'organizer_plan_claim' not in source
    assert 'migration_' not in source


def test_manual_passive_discovery_finds_later_automatic_work_and_hidden_resume_reattaches() -> None:
    run_node(r"""
await loadXingshiManualOverview();
const automatic={...fixture.makeRun(1,'queued'),run_id:'xrun_later_auto',created_at_unix_ms:fixture.now+1};
Object.assign(fixture.tasks[1],{active_run:automatic,last_attempt:automatic,can_start:false,disabled_reason:'in_flight'});
fixture.now+=16000;await runOneTimer();
assert.ok(app.innerHTML.includes('等待后台执行'));
assert.equal(fixture.calls.some(call=>call.action==='run_once'),false);
document.hidden=true;events.get('document:visibilitychange')();
const calls=fixture.calls.length;assert.equal(timers.size,0);
document.hidden=false;events.get('document:visibilitychange')();await runOneTimer();
assert.ok(fixture.calls.length>calls);assert.equal(fixture.calls.some(call=>call.action==='cancel'),false);
events.get('pagehide')();
""")


def test_manual_observation_failure_preserves_run_and_recovers_with_bounded_retry() -> None:
    run_node(r"""
await loadXingshiManualOverview();await click('daily_event');
const original=fixture.hostRequest;let fail=true;
fixture.hostRequest=(action,payload)=>action==='manual_status'&&payload.run_id&&fail
  ? Promise.reject(new Error('transport_disconnected')) : original(action,payload);
await runOneTimer();
assert.ok(app.innerHTML.includes('状态连接暂时中断'));
assert.equal(fixture.tasks[0].active_run.run_id,'xrun_fixture_0');
assert.equal(buttons.get('daily_event').disabled,false);
assert.equal(buttons.get('daily_event').textContent,'取消整理');
fail=false;fixture.now+=4001;await runOneTimer();
assert.equal(app.innerHTML.includes('状态连接暂时中断'),false);
assert.equal(fixture.calls.filter(call=>call.action==='run_once').length,1);
events.get('pagehide')();
""")


def test_unknown_submission_survives_page_leave_without_resubmission_or_cross_scope_leak() -> None:
    run_node(r"""
await loadXingshiManualOverview();
const original=fixture.hostRequest;
fixture.hostRequest=(action,payload)=>action==='run_once'?Promise.reject(new Error('lost_response')):original(action,payload);
await click('daily_event');events.get('pagehide')();await loadXingshiManualOverview();
assert.equal(buttons.get('daily_event').disabled,true);assert.ok(app.innerHTML.includes('提交结果尚未确认'));
await click('daily_event');assert.equal(fixture.calls.filter(call=>call.action==='run_once').length,0);
xingshiFormalDisplayScope={...xingshiFormalDisplayScope,identity_epoch:2};
events.get('xingshi-formal-display-scope')();await loadXingshiManualOverview();
assert.equal(app.innerHTML.includes('提交结果尚未确认'),false);
events.get('pagehide')();
""")


def test_manual_run_problem_exposes_phase_without_turning_step_count_into_percentage() -> None:
    run_node(r"""
const run={...fixture.makeRun(0,'failed'),phase:'xingshi.formal.commit',error_code:'xingshi.formal_output_hash_mismatch'};
assert.match(xingshiManualRunPresentation(run).text,/结果保存.*完整性/);
assert.equal(xingshiManualRunPresentation({...fixture.makeRun(0),progress:{completed_units:1,total_units:5}}).progress,null);
""")


def test_manual_schedule_copy_matches_existing_native_scheduler_without_defining_a_new_one() -> None:
    source = (UI / "xingshi-manual.js").read_text(encoding="utf-8")
    scheduler = (ROOT / "apps/yichen-desktop/src-tauri/src/xingshi_formal.rs").read_text(encoding="utf-8")
    scheduler = scheduler.split("fn organizer_due_periods_since(", 1)[1].split("fn organizer_formal_task_kind", 1)[0]
    for rule in [
        "local_date_time_hm_ms(day_end, 0, 5, timezone)",
        "local_date_time_hm_ms(week_end, 0, 10, timezone)",
        "local_date_time_hm_ms(month_end, 0, 20, timezone)",
        "local_date_time_hm_ms(year_end, 0, 30, timezone)",
        "local_date_time_hm_ms(backup_date, 2, 0, timezone)",
    ]:
        assert rule in scheduler
    for label in ["00:05", "周一00:10", "每月1日00:20", "每年1月1日00:30", "每月2日02:00"]:
        assert label in source


def test_cognition_followup_failure_never_hides_the_saved_result_or_restarts_cognition() -> None:
    run_node(r"""
const saved={...fixture.makeRun(1,'succeeded',true),phase:'xingshi.formal.finalize'};
for(const job_state of ['running','queued','paused','interrupted','failed','cancelled']) {
  const run={...saved,job_state,in_flight:!['failed','cancelled'].includes(job_state),
    error_code:job_state==='failed'?'notebook.reflection_submit_failed':null};
  assert.match(xingshiManualRunPresentation(run).text,/认知已整理并保存.*反思后续/);
  assert.equal(xingshiManualRunPresentation(run).text.includes('未推进整理时间'),false);
  const row={...fixture.tasks[1]};xingshiManualSettleRow(row,run,fixture.now);
  assert.equal(row.last_completed_at_unix_ms,saved.completed_at_unix_ms);
  assert.equal(row.last_completed_cutoff_unix_ms,saved.source_cutoff_unix_ms);
  assert.equal(row.disabled_reason,run.in_flight?'in_flight':'interval_too_short');
}
const failed={...saved,job_state:'failed',in_flight:false,can_retry_followup:true,error_code:'notebook.reflection_submit_failed'};
assert.equal(validateXingshiManualRun(failed),failed);
assert.throws(()=>validateXingshiManualRun({...failed,completion_confirmed:false}));
assert.throws(()=>validateXingshiManualRun({...failed,task_kind:'daily_event'}));
Object.assign(fixture.tasks[1],{last_attempt:failed,can_start:false,disabled_reason:'interval_too_short',
  last_completed_at_unix_ms:saved.completed_at_unix_ms,last_completed_cutoff_unix_ms:saved.source_cutoff_unix_ms});
await loadXingshiManualOverview();
assert.ok(app.innerHTML.includes('反思后续失败'));assert.ok(followupButtons.has(saved.task_kind));
const button=followupButtons.get(saved.task_kind);await Promise.all([button.onclick(),button.onclick()]);
assert.deepEqual(fixture.calls.filter(call=>call.action==='followup_retry').map(call=>call.payload),
  [{job_id:failed.job_id,expected_revision:4}]);
assert.equal(fixture.calls.some(call=>call.action==='run_once'),false);
assert.equal(fixture.tasks[1].last_attempt.run_id,saved.run_id);
assert.equal(fixture.tasks[1].last_attempt.completion_confirmed,true);
assert.ok(app.innerHTML.includes('反思后续等待执行或重试'));
events.get('pagehide')();
""")


def test_cognition_followup_lost_retry_response_reconciles_original_revision_without_resubmission() -> None:
    run_node(r"""
const failed={...fixture.makeRun(1,'succeeded',true),job_state:'failed',in_flight:false,
  can_retry_followup:true,phase:'xingshi.formal.finalize',error_code:'notebook.reflection_submit_failed'};
Object.assign(fixture.tasks[1],{last_attempt:failed,can_start:false,disabled_reason:'interval_too_short',
  last_completed_at_unix_ms:failed.completed_at_unix_ms,last_completed_cutoff_unix_ms:failed.source_cutoff_unix_ms});
await loadXingshiManualOverview();fixture.loseFollowupResponse=true;
await followupButtons.get(failed.task_kind).onclick();
assert.ok(app.innerHTML.includes('后续重试结果尚未确认'));
await refresh();
assert.equal(app.innerHTML.includes('提交结果尚未确认'),false);
assert.ok(app.innerHTML.includes('反思后续等待执行或重试'));
assert.equal(fixture.calls.filter(call=>call.action==='followup_retry').length,1);
assert.equal(fixture.calls.some(call=>call.action==='run_once'||call.action==='cancel'),false);
events.get('pagehide')();await loadXingshiManualOverview();
assert.equal(fixture.calls.filter(call=>call.action==='followup_retry').length,1);
events.get('pagehide')();
""")


def test_manual_progress_names_every_formal_operation_without_fabricating_model_progress() -> None:
    run_node(r"""
const phases=[
  ['xingshi.formal.preflight','核对任务'],['xingshi.formal.source_manifest','读取来源'],
  ['xingshi.formal.daily_event','整理事件'],
  ['xingshi.formal.daily_cognition_and_temporary_knowledge','整理认知与临时知识'],
  ['xingshi.formal.daily_relationship_and_organization','整理关系与组织'],
  ['xingshi.formal.weekly_journal_write','填写周记'],
  ['xingshi.formal.monthly_journal_write','填写月记'],
  ['xingshi.formal.yearly_journal_write','填写年记'],
  ['xingshi.formal.commit','保存整理结果'],['xingshi.formal.backup','备份数据'],
  ['xingshi.formal.finalize','确认完成状态'],
];
for(const [phase,label] of phases) {
  const display=xingshiManualRunPresentation({...fixture.makeRun(0),phase,progress:{completed_units:5,total_units:5}});
  assert.equal(display.phase,label);assert.equal(display.text,'正在'+label);
  assert.equal(display.progress,null);assert.equal(display.state,'running');
}
const unknown=xingshiManualRunPresentation({...fixture.makeRun(0),phase:'custom.source_probe'});
assert.equal(unknown.phase,'');assert.match(unknown.text,/具体阶段待确认/);
assert.equal(xingshiManualRunPresentation(fixture.makeRun(0,'queued')).state,'queued');
const retry=xingshiManualRunPresentation({...fixture.makeRun(0,'queued'),phase_attempt:1,phase_max_attempts:3});
assert.equal(retry.state,'retrying');assert.equal(retry.text,'等待重试');
""")


def test_manual_progress_metadata_is_additive_and_rejects_only_malformed_display_fields() -> None:
    run_node(r"""
const legacy=fixture.makeRun(0);assert.equal(validateXingshiManualRun(legacy),legacy);
const run={...legacy,phase_state:'pending',phase_attempt:1,phase_max_attempts:3,
  phase_started_at_unix_ms:null,updated_at_unix_ms:fixture.now,retry_at_unix_ms:fixture.now+3000,
  error_cause_code:'HUB-AGENT-TOOL-FAILURE-LIMIT'};
assert.equal(validateXingshiManualRun(run),run);
for(const patch of [{phase_attempt:-1},{phase_attempt:1.5},{phase_max_attempts:0},
  {phase_max_attempts:1,phase_attempt:2},{phase_started_at_unix_ms:0},
  {updated_at_unix_ms:'today'},{retry_at_unix_ms:-1},{error_cause_code:{}},{phase_state:[]}]) {
  assert.throws(()=>validateXingshiManualRun({...run,...patch}),/invalid_status/);
}
""")


def test_manual_initial_status_loading_is_not_a_claim_that_a_task_is_running() -> None:
    run_node(r"""
const original=fixture.hostRequest;let release;
fixture.hostRequest=(action,payload)=>action==='manual_status'&&!payload.run_id
  ? new Promise(resolve=>{release=()=>resolve(original(action,payload))}) : original(action,payload);
const loading=loadXingshiManualOverview();while(!release)await Promise.resolve();
assert.ok(app.innerHTML.includes('正在读取整理状态'));
assert.equal(app.innerHTML.includes('后台处理中'),false);
assert.equal([...buttons.values()].every(button=>button.disabled),true);
release();await loading;
assert.equal(app.innerHTML.includes('正在读取整理状态'),false);
assert.equal(buttons.get('daily_cognition_and_temporary_knowledge').disabled,false);
events.get('pagehide')();
""")


def test_manual_progress_panel_is_stable_and_preserves_open_details_on_real_changes() -> None:
    run_node(r"""
const run={...fixture.makeRun(1),phase:'xingshi.formal.daily_cognition_and_temporary_knowledge',
  phase_state:'running',phase_attempt:2,phase_max_attempts:3,
  phase_started_at_unix_ms:fixture.now-2000,updated_at_unix_ms:fixture.now-1000};
Object.assign(fixture.tasks[1],{active_run:run,last_attempt:run,can_start:false,disabled_reason:'in_flight'});
await loadXingshiManualOverview();
assert.ok(app.innerHTML.includes('正在整理认知与临时知识'));
assert.ok(app.innerHTML.includes('2 / 3 次'));assert.ok(app.innerHTML.includes('本次阶段开始'));
assert.equal(app.innerHTML.includes('<progress'),false);assert.equal(app.innerHTML.includes('%'),false);
const detail=app.querySelectorAll('[data-manual-run-details]')[0];detail.open=true;
const writes=stateWrites,renderCount=renders,calls=fixture.calls.length;
await runOneTimer();
assert.equal(stateWrites,writes,'unchanged metadata must not replace the status panel');
assert.equal(renders,renderCount);assert.equal(fixture.calls.length,calls+1,'only the existing single-run probe runs');
assert.equal(app.querySelectorAll('[data-manual-run-details]')[0].open,true);
run.phase='xingshi.formal.commit';run.updated_at_unix_ms=fixture.now;
await runOneTimer();
assert.ok(app.innerHTML.includes('正在保存整理结果'));
assert.equal(app.querySelectorAll('[data-manual-run-details]')[0].open,true);
assert.equal(fixture.calls.some(call=>call.action==='run_once'),false);
events.get('pagehide')();
""")


def test_manual_retry_panel_uses_recorded_attempts_and_schedule_not_elapsed_progress() -> None:
    run_node(r"""
const run={...fixture.makeRun(1,'queued'),phase:'xingshi.formal.daily_cognition_and_temporary_knowledge',
  phase_state:'pending',phase_attempt:1,phase_max_attempts:3,retry_at_unix_ms:fixture.now+3000,
  phase_started_at_unix_ms:null,updated_at_unix_ms:fixture.now};
Object.assign(fixture.tasks[1],{active_run:run,last_attempt:run,can_start:false,disabled_reason:'in_flight'});
await loadXingshiManualOverview();
assert.ok(app.innerHTML.includes('data-manual-run-state="retrying"'));
assert.ok(app.innerHTML.includes('等待重试'));assert.ok(app.innerHTML.includes('1 / 3 次'));
assert.ok(app.innerHTML.includes('重试安排'));assert.equal(app.innerHTML.includes('<progress'),false);
const first=app.innerHTML;fixture.now+=2000;await runOneTimer();
assert.equal(app.innerHTML,first,'elapsed time alone does not advance a task or animate progress');
assert.equal(fixture.calls.some(call=>call.action!=='manual_status'&&call.action!=='settings_get'&&call.action!=='health'),false);
events.get('pagehide')();
""")


def test_manual_missing_active_observation_cannot_erase_a_known_task_or_unlock_start() -> None:
    run_node(r"""
const run={...fixture.makeRun(1),phase:'xingshi.formal.daily_cognition_and_temporary_knowledge',phase_attempt:2};
Object.assign(fixture.tasks[1],{active_run:run,last_attempt:run,can_start:false,disabled_reason:'in_flight'});
await loadXingshiManualOverview();
Object.assign(fixture.tasks[1],{active_run:null,last_attempt:null,can_start:true,disabled_reason:null});
await refresh();
assert.ok(app.innerHTML.includes('正在整理认知与临时知识'));
assert.ok(app.innerHTML.includes('保留上次已确认状态'));
assert.ok(app.innerHTML.includes('data-manual-run-state="observation_unavailable"'));
assert.equal(buttons.get(run.task_kind).textContent,'取消整理');
assert.equal(fixture.calls.some(call=>call.action==='run_once'),false);
const failed={...run,job_state:'failed',status:'failed',in_flight:false,error_code:'xingshi.formal.analysis_failed'};
fixture.tasks[1].last_attempt=failed;await refresh();
assert.ok(app.innerHTML.includes('整理失败，未推进整理时间'));
assert.equal(app.innerHTML.includes('保留上次已确认状态'),false);
assert.equal(buttons.get(run.task_kind).disabled,false);
events.get('pagehide')();
""")


def test_manual_root_error_has_human_primary_copy_and_escaped_supporting_details() -> None:
    run_node(r"""
const run={...fixture.makeRun(1,'failed'),phase:'xingshi.formal.daily_cognition_and_temporary_knowledge',
  phase_attempt:3,phase_max_attempts:3,error_code:'xingshi.formal.analysis_failed',
  error_cause_code:'HUB-AGENT-TOOL-FAILURE-LIMIT'};
fixture.tasks[1].last_attempt=run;await loadXingshiManualOverview();
const text=xingshiManualRunPresentation(run).text;
assert.match(text,/工具调用连续失败/);assert.equal(text.includes(run.error_code),false);
assert.equal(text.includes(run.error_cause_code),false);
assert.ok(app.innerHTML.includes('<summary>任务详情</summary>'));
assert.ok(app.innerHTML.includes('<code>HUB-AGENT-TOOL-FAILURE-LIMIT</code>'));
assert.ok(app.innerHTML.includes('3 / 3 次'));
run.error_cause_code='<img src=x onerror=alert(1)>';await refresh();
assert.equal(app.innerHTML.includes('<img'),false);
assert.ok(app.innerHTML.includes('&lt;img src=x onerror=alert(1)&gt;'));
events.get('pagehide')();
""")


def test_manual_all_six_active_task_buttons_cancel_the_original_job_without_readiness_gate() -> None:
    run_node(r"""
for(let index=0;index<6;index++) {
  const run=fixture.makeRun(index,'queued');
  Object.assign(fixture.tasks[index],{active_run:run,last_attempt:run,can_start:false,disabled_reason:'model_not_ready'});
}
fixture.health.beichen_analysis_ready=false;installCancelFixture();
await loadXingshiManualOverview();
for(const chain of XINGSHI_MANUAL_CHAINS) {
  const button=buttons.get(chain.kind);assert.equal(button.textContent,'取消整理');assert.equal(button.disabled,false);
  const original=fixture.tasks.find(task=>task.task_kind===chain.kind).active_run;
  await click(chain.kind);
  assert.deepEqual(fixture.calls.filter(call=>call.action==='cancel').at(-1).payload,
    {job_id:original.job_id,expected_revision:4});
  assert.equal(button.textContent,'正在取消');assert.equal(button.disabled,true);
  assert.ok(app.innerHTML.includes('取消请求已接受，等待后台结束'));
}
assert.equal(fixture.calls.filter(call=>call.action==='cancel').length,6);
assert.equal(fixture.calls.some(call=>call.action==='run_once'),false);
assert.equal(buttons.get('monthly_backup').textContent,'立即备份');
events.get('pagehide')();
""")


def test_manual_created_job_waits_for_revision_before_enabling_cancel() -> None:
    run_node(r"""
const run={...fixture.makeRun(0,'created'),job_revision:0};
Object.assign(fixture.tasks[0],{active_run:run,last_attempt:run,can_start:false,disabled_reason:'in_flight'});
installCancelFixture();await loadXingshiManualOverview();
assert.equal(buttons.get(run.task_kind).textContent,'取消整理');assert.equal(buttons.get(run.task_kind).disabled,true);
await click(run.task_kind);assert.equal(fixture.calls.some(call=>call.action==='cancel'),false);
run.job_revision=1;run.job_state='queued';await refresh();
assert.equal(buttons.get(run.task_kind).disabled,false);
await click(run.task_kind);
assert.deepEqual(fixture.calls.filter(call=>call.action==='cancel').map(call=>call.payload),
  [{job_id:run.job_id,expected_revision:1}]);
events.get('pagehide')();
""")


def test_manual_cancel_pending_rejects_double_click_and_queued_terminal_is_not_physical_exit_claim() -> None:
    run_node(r"""
const run=fixture.makeRun(0,'queued');
Object.assign(fixture.tasks[0],{active_run:run,last_attempt:run,can_start:false,disabled_reason:'in_flight'});
installCancelFixture({terminal:true});const original=fixture.hostRequest;let release,requests=0;
fixture.hostRequest=(action,payload)=>action==='cancel'?new Promise(resolve=>{
  requests+=1;release=()=>resolve(original(action,payload));
}):original(action,payload);
await loadXingshiManualOverview();
const cancelling=click(run.task_kind);while(!release)await Promise.resolve();
assert.equal(buttons.get(run.task_kind).textContent,'正在取消');assert.equal(buttons.get(run.task_kind).disabled,true);
await click(run.task_kind);assert.equal(requests,1);
release();await cancelling;
assert.ok(app.innerHTML.includes('已取消，未提交结果已撤回'));
assert.equal(app.innerHTML.includes('所有外部调用已退出'),false);
assert.equal(buttons.get(run.task_kind).textContent,'重新整理');assert.equal(buttons.get(run.task_kind).disabled,false);
assert.equal(fixture.calls.some(call=>call.action==='run_once'),false);
events.get('pagehide')();
""")


def test_manual_lost_cancel_response_observes_original_run_and_never_resends_on_reentry() -> None:
    run_node(r"""
const run=fixture.makeRun(0);
Object.assign(fixture.tasks[0],{active_run:run,last_attempt:run,can_start:false,disabled_reason:'in_flight'});
installCancelFixture({loseResponse:true});await loadXingshiManualOverview();
await click(run.task_kind);
assert.equal(buttons.get(run.task_kind).textContent,'取消待确认');assert.equal(buttons.get(run.task_kind).disabled,true);
assert.ok(app.innerHTML.includes('取消结果尚未确认'));
events.get('pagehide')();await loadXingshiManualOverview();
assert.equal(buttons.get(run.task_kind).textContent,'正在取消');assert.equal(buttons.get(run.task_kind).disabled,true);
assert.equal(app.innerHTML.includes('取消结果尚未确认'),false);
await click(run.task_kind);await runOneTimer();
assert.equal(fixture.calls.filter(call=>call.action==='cancel').length,1);
assert.equal(fixture.calls.some(call=>call.action==='run_once'),false);
events.get('pagehide')();
""")


def test_manual_unknown_cancel_does_not_infer_acceptance_from_an_unrelated_job_revision() -> None:
    run_node(r"""
const run=fixture.makeRun(0);
Object.assign(fixture.tasks[0],{active_run:run,last_attempt:run,can_start:false,disabled_reason:'in_flight'});
installCancelFixture({loseResponse:true,leaveRunning:true});await loadXingshiManualOverview();
await click(run.task_kind);await runOneTimer();
assert.equal(run.job_revision,5);assert.equal(run.job_state,'running');
assert.equal(buttons.get(run.task_kind).textContent,'取消待确认');
assert.ok(app.innerHTML.includes('取消结果尚未确认'));
await click(run.task_kind);await refresh();
assert.equal(fixture.calls.filter(call=>call.action==='cancel').length,1);
Object.assign(run,{job_state:'failed',status:'failed',in_flight:false});
fixture.tasks[0].active_run=null;fixture.tasks[0].last_attempt=run;
await runOneTimer();
assert.equal(buttons.get(run.task_kind).textContent,'重新整理');
assert.equal(app.innerHTML.includes('取消结果尚未确认'),false);
assert.equal(fixture.calls.some(call=>call.action==='run_once'),false);
events.get('pagehide')();
""")


def test_manual_no_effect_cancel_rejection_requires_fresh_original_state_before_manual_retry() -> None:
    run_node(r"""
for(const code of ['xingshi.formal.cancel_revision_conflict','xingshi.formal.cancel_not_active']) {
  fixture=createXingshiManualFixture('all_ready');
  const run=fixture.makeRun(0);
  Object.assign(fixture.tasks[0],{active_run:run,last_attempt:run,can_start:false,disabled_reason:'in_flight'});
  installCancelFixture();const original=fixture.hostRequest;let reject=true;
  fixture.hostRequest=(action,payload)=>{
    if(action==='cancel'&&reject){fixture.calls.push({action,payload:structuredClone(payload)});return Promise.reject(new Error(code))}
    return original(action,payload);
  };
  await loadXingshiManualOverview();await click(run.task_kind);
  assert.ok(app.innerHTML.includes('本次未提交取消请求'));
  assert.equal(app.innerHTML.includes('取消结果尚未确认'),false);
  assert.equal(buttons.get(run.task_kind).disabled,true);
  await click(run.task_kind);assert.equal(fixture.calls.filter(call=>call.action==='cancel').length,1);
  reject=false;run.job_revision=5;await runOneTimer();
  assert.equal(buttons.get(run.task_kind).disabled,false);
  await click(run.task_kind);
  assert.deepEqual(fixture.calls.filter(call=>call.action==='cancel').map(call=>call.payload.expected_revision),[4,5]);
  events.get('pagehide')();
}
""")


def test_manual_cancel_cognition_followup_preserves_saved_result_and_never_reruns_cognition() -> None:
    run_node(r"""
const run={...fixture.makeRun(1,'succeeded',true),job_state:'running',in_flight:true,
  phase:'xingshi.formal.finalize',phase_attempt:1};
Object.assign(fixture.tasks[1],{active_run:run,last_attempt:run,can_start:false,disabled_reason:'in_flight',
  last_completed_at_unix_ms:run.completed_at_unix_ms,last_completed_cutoff_unix_ms:run.source_cutoff_unix_ms});
installCancelFixture({terminal:true});await loadXingshiManualOverview();
assert.equal(buttons.get(run.task_kind).textContent,'取消后续');
await click(run.task_kind);
assert.match(app.innerHTML,/认知已整理并保存.*反思后续已取消/);
assert.equal(app.innerHTML.includes('未推进整理时间'),false);
assert.equal(buttons.get(run.task_kind).disabled,true);
assert.ok(app.innerHTML.includes(xingshiManualTimestamp(run.source_cutoff_unix_ms,'Asia/Hong_Kong')));
assert.equal(fixture.tasks[1].last_attempt.completion_confirmed,true);
assert.equal(fixture.tasks[1].last_completed_at_unix_ms,run.completed_at_unix_ms);
assert.equal(fixture.calls.filter(call=>call.action==='cancel').length,1);
assert.equal(fixture.calls.some(call=>call.action==='run_once'||call.action==='followup_retry'),false);
events.get('pagehide')();
""")


def test_manual_noncognition_saved_receipt_and_cancelled_queue_preserve_completion_without_reflection_copy() -> None:
    run_node(r"""
for(const index of [0,2,3,4,5]) {
  const run={...fixture.makeRun(index,'succeeded',true),job_state:'cancelled',in_flight:false,
    phase:'xingshi.formal.finalize',error_code:'xingshi.formal.cancel.user'};
  assert.equal(validateXingshiManualRun(run),run);
  const display=xingshiManualRunPresentation(run);
  assert.equal(display.text,'结果已保存，后续收尾已取消');
  assert.equal(display.state,'cancelled');assert.equal(display.tone,'warning');
  assert.equal(display.text.includes('反思'),false);assert.equal(display.text.includes('未提交结果已撤回'),false);
  const row={...fixture.tasks[index]};xingshiManualSettleRow(row,run,fixture.now);
  assert.equal(row.last_completed_at_unix_ms,run.completed_at_unix_ms);
  assert.equal(row.last_completed_cutoff_unix_ms,run.source_cutoff_unix_ms);
  assert.equal(row.completed_this_period,true);assert.equal(row.can_start,false);
  assert.equal(row.active_run,null);
}
""")


def test_manual_noncognition_saved_receipt_keeps_queued_running_and_other_closing_states_visible() -> None:
    run_node(r"""
for(const index of [0,2,3,4,5]) {
  for(const job_state of ['created','queued','running','pause_requested','paused','cancel_requested','interrupted','failed']) {
    const run={...fixture.makeRun(index,'succeeded',true),job_state,in_flight:job_state!=='failed',
      phase:'xingshi.formal.finalize',phase_attempt:job_state==='queued'?2:1,phase_max_attempts:3,
      error_code:job_state==='failed'?'xingshi.formal.fixture_error':null};
    const display=xingshiManualRunPresentation(run);
    assert.match(display.text,/^结果已保存，.*后续收尾/);
    assert.equal(display.text.includes('反思'),false);assert.notEqual(display.state,'completed');
    if(job_state==='queued')assert.equal(display.state,'retrying');
    if(job_state==='running')assert.equal(display.text,'结果已保存，正在完成后续收尾');
    const row={...fixture.tasks[index]};xingshiManualSettleRow(row,run,fixture.now);
    assert.equal(row.last_completed_at_unix_ms,run.completed_at_unix_ms);
    assert.equal(row.last_completed_cutoff_unix_ms,run.source_cutoff_unix_ms);
    assert.equal(row.can_start,false);assert.equal(row.active_run===run,run.in_flight);
  }
}
""")


def test_manual_cancel_noncognition_after_commit_preserves_saved_times_and_never_restarts_the_task() -> None:
    run_node(r"""
for(const index of [0,2,3,4,5]) {
  fixture=createXingshiManualFixture('all_ready');
  const run={...fixture.makeRun(index,'succeeded',true),job_state:'running',in_flight:true,
    phase:'xingshi.formal.finalize',phase_attempt:1};
  Object.assign(fixture.tasks[index],{active_run:run,last_attempt:run,can_start:false,disabled_reason:'in_flight',
    completed_this_period:true,last_completed_at_unix_ms:run.completed_at_unix_ms,
    last_completed_cutoff_unix_ms:run.source_cutoff_unix_ms});
  installCancelFixture({terminal:true});await loadXingshiManualOverview();
  assert.equal(buttons.get(run.task_kind).textContent,'取消后续');
  assert.ok(app.innerHTML.includes('结果已保存，正在完成后续收尾'));
  await click(run.task_kind);
  assert.ok(app.innerHTML.includes('结果已保存，后续收尾已取消'));
  assert.equal(app.innerHTML.includes('反思'),false);
  assert.equal(app.innerHTML.includes('未提交结果已撤回'),false);
  assert.equal(buttons.get(run.task_kind).disabled,true);
  assert.ok(app.innerHTML.includes('结果保存'));
  assert.ok(app.innerHTML.includes(xingshiManualTimestamp(run.completed_at_unix_ms,'Asia/Hong_Kong')));
  assert.ok(app.innerHTML.includes(xingshiManualTimestamp(run.source_cutoff_unix_ms,'Asia/Hong_Kong')));
  assert.equal(fixture.tasks[index].last_attempt.completion_confirmed,true);
  assert.equal(fixture.tasks[index].last_completed_at_unix_ms,run.completed_at_unix_ms);
  assert.equal(fixture.calls.filter(call=>call.action==='cancel').length,1);
  assert.equal(fixture.calls.some(call=>call.action==='run_once'||call.action==='followup_retry'),false);
  events.get('pagehide')();
}
""")
