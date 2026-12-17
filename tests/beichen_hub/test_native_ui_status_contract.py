from __future__ import annotations

from pathlib import Path
import subprocess

from core.beichen_hub import native_frontend


def _run_node_harness(tmp_path: Path, name: str, source: str) -> None:
    harness = tmp_path / name
    harness.write_text(source, encoding="utf-8")
    subprocess.run(
        ["node", str(harness)],
        check=True,
        capture_output=True,
        text=True,
    )


def test_status_pages_render_authoritative_health_and_safe_event_fields(
    tmp_path: Path,
) -> None:
    root = Path(native_frontend.__file__).with_name("native_ui")
    _run_node_harness(
        tmp_path,
        "status-contract.js",
        r"""
const embedded=true,assistantName='北辰',DEFAULT_PAGE_SIZE=20;
const window={parent:{}};
const apiCalls=[],elements=new Map(),detailButtons=[
  {dataset:{errorDetail:'0'},onclick:null},{dataset:{errorDetail:'1'},onclick:null},
];
const element=()=>({innerHTML:'',textContent:'',value:'',className:'',onchange:null,
  classList:{remove:()=>{},toggle:()=>{}},querySelectorAll:()=>[]});
const statusAlert=element(), statusFields=new Map(), statusGrid={isConnected:true,setAttribute:()=>{},
  querySelectorAll:()=>[...statusFields.values()]};
const app={innerHTML:'',querySelector:selector=>{
  if(selector!=='.v3StatusCards')return statusAlert;
  for(const [,label,value] of app.innerHTML.matchAll(/class="v3Fact"><span>(.*?)<\/span><strong>(.*?)<\/strong>/g))
    statusFields.set(label,{textContent:value});
  return statusGrid;
},querySelectorAll:selector=>selector==='[data-error-detail]'?detailButtons:[]};
const byId=id=>{if(!elements.has(id))elements.set(id,element());return elements.get(id)};
const escapeHtml=value=>String(value??'');
const routeLabel=value=>`${value.channel_id} / ${value.model_id} (${value.provider_id})`;
const refreshToolbarMarkup=()=>'<div></div>';
const createRefreshController=()=>({bind:()=>{}});
const mountV3PageFrame=()=>{};
const v3Href=view=>'/?v3='+view;
let pager=null;
const renderPager=(host,state,total,onChange,options)=>{pager={total,options}};
const health={frontend:{status:'healthy'},hub:{status:'degraded',generation:7,active_runs:2,waiting_runs:3,queued_runs:4,component_health:{
  sequence_protocol_runtime:{status:'healthy'},sequence_protocol_registry:{status:'degraded'},
  sequence_protocol_interface_registry:{status:'healthy'},xingshi_graph:{status:'healthy'},
  schedule_event_source:{status:'degraded'},module_health_maintenance:{status:'healthy'},
}},desktop_work_mode:{mode_id:2,title:'专注'}};
const settings={selected:{channel_id:'volcengine',model_id:'ark-code-latest'},
  routes:[{channel_id:'volcengine',model_id:'ark-code-latest',provider_id:'volcengine'}],
  roles:{vision:null,stt:{enabled:false},tts:{enabled:true}}};
const onebot={onebot_server:{status:'healthy',connected_clients:1,last_error:null}};
const events={records:[
  {timestamp:'2026-09-05T01:00:00Z',severity:'info',record_kind:'trace',name:'run.started',
   category:'runtime',source_component:'beichen.runtime',run_id:'RUN_1',payload:{secret:'raw'},
   internal_ledger_payload:{secret:'hidden'},detail:{secret:'hidden'},payload_keys:['phase']},
  {timestamp:'2026-09-05T02:00:00Z',severity:'error',record_kind:'system',name:'run.failed',
   source_component:'beichen.runtime',event_id:'EVENT_2'},
],total:42,offset:0,limit:20};
const api=async url=>{apiCalls.push(url);
  if(url==='/api/health?include_desktop_work_mode=true')return health;if(url==='/api/settings')return settings;
  if(url==='/api/onebot/settings')return onebot;if(url.startsWith('/api/system_events'))return events;
  throw new Error('unexpected API '+url)};
const beichenSettingsHostRequest=()=>{throw new Error('overview must not enter the exclusive native work lane');};
"""
        + (root / "status.js").read_text(encoding="utf-8")
        + """
(async()=>{
  await loadStatusOverview();
  const overview=[...statusFields].flatMap(([label,field])=>[label,field.textContent]);
  if(apiCalls.length!==3||!apiCalls.includes('/api/health?include_desktop_work_mode=true'))
    throw new Error('work mode did not reuse the owner health request');
  if(apiCalls.some(url=>url.startsWith('/api/automation')))
    throw new Error('status fetched automation instead of hub component health');
  if(apiCalls.includes('/api/module01/activity') || statusFields.get('排队').textContent!=='4')
    throw new Error('overview should read runtime counters without expanding activity history');
  for(const text of ['2 · 专注','运行 healthy · 目录 degraded · 接口 healthy','星识云图','自动任务','本页读取时间','未配置 / 关闭'])
    if(!overview.includes(text))throw new Error('missing authoritative status '+text);
  if(overview.includes('阻塞')||overview.includes('按角色配置'))
    throw new Error('status rendered fields absent from the contract');
  if(!overview.includes('volcengine / ark-code-latest (volcengine)')||overview.includes('undefined'))
    throw new Error('status failed to resolve the slim selected route against the route catalog');
  for(const routes of [undefined,[],[{channel_id:'volcengine',model_id:'ark-code-latest'}]])
    if(statusSelectedModelLabel({selected:settings.selected,routes})!=='volcengine / ark-code-latest')
      throw new Error('missing route metadata did not use the safe binding label');
  for(const selected of [undefined,null,{}, {channel_id:'volcengine'}])
    if(statusSelectedModelLabel({selected})!=='未绑定')
      throw new Error('invalid selected route did not render the unbound state');
  delete health.desktop_work_mode;
  await loadStatusOverview();
  if(statusFields.get('当前工作状态').textContent!=='未报告'||!statusAlert.textContent.includes('工作状态'))
    throw new Error('missing owner projection was treated as a valid default');

  await loadErrorLog();
  if(!app.innerHTML.includes('>info<')||!app.innerHTML.includes('>error<')||
     !app.innerHTML.includes('>trace<')||!app.innerHTML.includes('>system<'))
    throw new Error('system event severities or kinds were hidden');
  if(pager.total!==42||pager.options.label!=='系统日志')
    throw new Error('system event total was replaced with a filtered-page total');
  detailButtons[0].onclick();
  const detail=byId('errorDetail').textContent;
  if(!detail.includes('run.started')||detail.includes('internal_ledger_payload')||
     detail.includes('hidden')||detail.includes('raw')||detail.includes('"payload"'))
    throw new Error('event detail exposed an unsafe payload: '+detail);
})().catch(error=>{console.error(error);process.exitCode=1});
""",
    )


def test_free_plan_row_and_detail_use_notification_contract(tmp_path: Path) -> None:
    root = Path(native_frontend.__file__).with_name("native_ui")
    _run_node_harness(
        tmp_path,
        "automation-contract.js",
        """
const v3View='automation-free',embedded=false,DEFAULT_PAGE_SIZE=20;
const elements=new Map(),detailButton={dataset:{automationDetail:'SCHEDULE_1'},onclick:null};
const element=()=>({innerHTML:'',textContent:'',value:'',checked:false,disabled:false,
  onclick:null,onchange:null,querySelectorAll:()=>[]});
const app={innerHTML:'',querySelectorAll:selector=>selector==='[data-automation-detail]'?[detailButton]:[]};
const byId=id=>{if(!elements.has(id))elements.set(id,element());return elements.get(id)};
const escapeHtml=value=>String(value??'');
const refreshToolbarMarkup=()=>'<div></div>';
const renderPager=()=>{};
const createRefreshController=()=>({bind:()=>{}});
const mountV3PageFrame=()=>{};
const jsonBody=value=>value;
const confirm=()=>true;
const item={schedule_id:'SCHEDULE_1',name_zh:'晨间计划',status:'active',
  next_fire_at:'2026-09-06T01:00:00Z',execution_time:{trigger_type:'daily'},
  planner:{kind:'person',display_name:'管理员'},planner_display:'管理员',goal:'整理信息',
  content:'执行正式整理',make_up:true,make_up_label:'是',notify_beichen:true,
  notification_prompt:'完成后汇报摘要',last_result:{status:'completed',summary:'完成'}};
const api=async url=>{if(url==='/api/automation?board=free&page=1&page_size=20')return {
  items:[item],total:1,page:1,page_size:20,
  free_plan_request_policy:{prompt:''}};
  throw new Error('unexpected API '+url)};
const xingshiFormalHostRequest=async()=>{throw new Error('unexpected bridge call')};
"""
        + (root / "automation.js").read_text(encoding="utf-8")
        + """
(async()=>{
  const row=freePlanRow(item);
  if(!row.includes('管理员')||!row.includes('通知北辰'))
    throw new Error('free plan row ignored planner or notification fields: '+row);
  const denied = {status:'failed',run_id:null,summary:'do-not-echo'};
  const ended = freePlanRow({...item,status:'completed',last_result:denied});
  if(!ended.includes('已结束')||!ended.includes('执行失败')||ended.includes(item.next_fire_at)
      ||ended.includes('do-not-echo')||ended.includes('已完成'))
    throw new Error('plan expiry hid a denied wakeup or advertised a stale next trigger: '+ended);
  const active = freePlanRow({...item,last_result:denied});
  if(!active.includes('启用中')||!active.includes('执行失败')||active.split(item.next_fire_at).length!==2)
    throw new Error('a failed occurrence should not retire an active plan or repeat its next time');
  const uncertain = {status:'failed',receipt:{status:'effect_unknown'}};
  if(!freePlanRow({...item,last_result:uncertain}).includes('执行结果未确认')
      ||!freePlanRow({...item,last_result:null}).includes('暂无记录'))
    throw new Error('unknown receipt and no occurrence must not be reported as success or failure');
  await loadAutomation();
  if(app.innerHTML.includes('allowNonCorePlanRequests')||app.innerHTML.includes('计划请求门禁'))
    throw new Error('free plan UI retained a second authorization switch');
  detailButton.onclick();
  const detail=byId('automationDetail').innerHTML;
  for(const text of ['通知北辰','完成后汇报摘要','整理信息','执行正式整理','>是<'])
    if(!detail.includes(text))throw new Error('free plan detail missing '+text);
  if(detail.includes('undefined'))throw new Error('free plan detail used obsolete fields');
})().catch(error=>{console.error(error);process.exitCode=1});
""",
    )
