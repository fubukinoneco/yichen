from __future__ import annotations

from pathlib import Path
import subprocess

from core.beichen_hub import native_frontend
from core.beichen_hub import BeichenApplication, LLMCoreMaintenanceConfig


def test_native_ui_template_is_split_and_loaded_in_fixed_order() -> None:
    root = Path(native_frontend.__file__).with_name("native_ui")
    expected = {
        "index.html",
        "shell.css",
        "canvas.css",
        "components.css",
        "xingshi.css",
        "chat.css",
        "governance.css",
        "table-fields.css",
        "responsive.css",
        "v3.css",
        "appearance-theme.css",
        "settings-foundation.css",
        "shared.js",
        "settings-primitives.js",
        "settings-leave.js",
        "navigation.js",
        "bridges.js",
        "pagination.js",
        "status.js",
        "persona.js",
        "persona-runtime.js",
        "model-connection.js",
        "model-local-speech.js",
        "model-channel-editor.js",
        "model.js",
        "qq.js",
        "external.js",
        "chat.js",
        "sequence.js",
        "table-fields.js",
        "formal-tables.js",
        "formal-table-dialogs.js",
        "formal-memory.js",
        "xingshi-canvas.js",
        "automation.js",
        "governance.js",
        "diagnostics.js",
        "appearance-theme.js",
        "bootstrap.js",
    }
    assert all((root / name).is_file() for name in expected)
    assert "{{NATIVE_UI_STYLES}}" not in native_frontend._PAGE_TEMPLATE
    assert "{{NATIVE_UI_SCRIPTS}}" not in native_frontend._PAGE_TEMPLATE
    template = native_frontend._PAGE_TEMPLATE
    assert template.index("function modelConnectionTestHtml(") < template.index("function createLocalSpeechEditors(")
    assert template.index("function createLocalSpeechEditors(") < template.index("function createForgeChannelEditor(")
    assert template.index("function createForgeChannelEditor(") < template.index("async function loadForgeChannels()")
    assert template.index("function bindXingshiMigrationSettings(") < template.index("async function loadModule01RuntimeSettings(")
    assert template.index("async function submitXingshiBusinessMutation(") < template.index("async function openXingshiRecordDialog(")
    assert template.index("async function openXingshiRecordDialog(") < template.index("async function loadFormalMemoryTable(")
    assert template.index("function settingsNativeNavItem(") < template.index("function mountV3PageFrame(")
    assert template.index("function inspectSettingsNavigation(") < template.index('"yichen.desktop.beichen_settings_ui"')
    for name in ("appearance-theme.css", "appearance-theme.js", "settings-foundation.css", "settings-primitives.js", "settings-leave.js"):
        assert template.count((root / name).read_text(encoding="utf-8")) == 1


def test_module08_navigation_and_model_qq_save_boundaries_are_present() -> None:
    root = Path(native_frontend.__file__).with_name("native_ui")
    navigation = (root / "navigation.js").read_text(encoding="utf-8")
    model = (root / "model.js").read_text(encoding="utf-8")
    qq = (root / "qq.js").read_text(encoding="utf-8")
    persona = (root / "persona.js").read_text(encoding="utf-8")

    assert "const v3SectionIcons" in navigation
    assert "v3TopNav" not in navigation
    assert all(f'"{category}"' in navigation for category in ("basic", "forge", "sequence", "xingshi", "external", "automation"))
    assert "function mountV3PageFrame()" in navigation
    assert '"/settings"' in navigation and '"basic-status"' in navigation
    assert "savePrimaryModel" in model
    assert "saveSpecialistModels" in model
    assert "update_personality_runtime" in model
    assert "async function loadQQV3()" in qq
    assert "verifyCandidate" in qq and "confirmed" in qq
    assert "work_mode_read" in persona
    assert "work_mode_selection" in persona
    assert 'hostRequest("work_mode_switch"' not in persona
    assert "saveBasicPersona" in persona


def test_native_ui_domain_files_remain_reviewable() -> None:
    root = Path(native_frontend.__file__).with_name("native_ui")
    scripts = list(root.glob("*.js"))

    assert not (root / "settings.js").exists()
    assert not (root / "forge.js").exists()
    assert not (root / "xingshi.js").exists()
    assert scripts
    for script in scripts:
        source = script.read_text(encoding="utf-8")
        assert len(source.splitlines()) < 1_000, script.name
        assert len(source.encode("utf-8")) < 70_000, script.name


def test_qq_account_explains_manual_self_identity_registration() -> None:
    root = Path(native_frontend.__file__).with_name("native_ui")
    source = (root / "qq.js").read_text(encoding="utf-8")
    assert 'aria-describedby="qqSelfIdentityHint"' in source
    assert 'id="qqSelfIdentityHint"' in source
    assert "更换 QQ 号后，也请告知 AI 更新" in source
    assert "此处不会自动登记到社会关系库" in source


def test_qq_listener_summary_distinguishes_binding_fallback_from_connection() -> None:
    root = Path(native_frontend.__file__).with_name("native_ui")
    source = (root / "qq.js").read_text(encoding="utf-8")
    helpers = source.split("async function loadQQV3()", 1)[0]
    subprocess.run(
        ["node", "-"],
        input=helpers + """
const assert = require('node:assert/strict');
const fallback = qqListenerSummary({
  status: 'degraded', bind_fallback_error: 'previous wildcard bind failure',
  host: '0.0.0.0', port: 6200, path: '/ws',
  bound_host: '127.0.0.1', bound_port: 6200, bound_path: '/ws',
  connected_clients: 1,
});
assert.equal(fallback.statusLabel, '监听范围降级');
assert.equal(fallback.connectionLabel, '已连接');
assert.equal(fallback.configuredAddress, '0.0.0.0:6200/ws');
assert.equal(fallback.actualAddress, '127.0.0.1:6200/ws');
const processing = qqListenerSummary({status: 'degraded', connected_clients: 1});
assert.equal(processing.statusLabel, null);
assert.equal(processing.connectionLabel, '已连接');
assert.equal(processing.actualAddress, '未监听');
const disconnected = qqListenerSummary({status: 'healthy', connected_clients: 0});
assert.equal(disconnected.statusLabel, null);
assert.equal(disconnected.connectionLabel, '未连接');
const stopped = qqListenerSummary({status: 'stopped',
  bound_host: '127.0.0.1', bound_port: 6200, bound_path: '/ws'});
assert.equal(stopped.actualAddress, '未监听');
assert.equal(qqListenerSummary({status: 'failed'}).actualAddress, '未确认');
""",
        check=True,
        capture_output=True,
        encoding="utf-8",
    )
    assert source.count("启动时绑定回退原因") == 2
    assert "health.last_error || health.bind_fallback_error" not in source


def test_sequence_is_read_only_and_formal_tables_use_protected_host_save() -> None:
    root = Path(native_frontend.__file__).with_name("native_ui")
    sequence = (root / "sequence.js").read_text(encoding="utf-8")
    tables = (root / "formal-tables.js").read_text(encoding="utf-8")
    pagination = (root / "pagination.js").read_text(encoding="utf-8")
    canvas = (root / "xingshi-canvas.js").read_text(encoding="utf-8")
    governance = (root / "governance.js").read_text(encoding="utf-8")

    assert "localStorage" not in sequence
    assert "simulation" not in sequence
    assert "sequence_human_write" not in sequence
    assert "business_save" in tables
    assert "business_get" in tables
    assert "notebook_save" in tables
    assert "requestProtectedSave" in tables
    assert "PAGE_SIZE_OPTIONS" in pagination
    assert all(str(size) in pagination for size in (1, 5, 10, 20, 50, 100))
    assert "data-page-jump" in pagination
    assert "graph_read" in canvas
    assert all(action in governance for action in ("group_list", "core_list", "proposal_list"))
    assert "BeichenTableFields.renderRelationshipEditor" in tables
    assert "BeichenTableFields.readRelationshipEditor" in tables
    memory = (root / "formal-memory.js").read_text(encoding="utf-8")
    assert "BeichenTableFields.renderMemoryZonesEditor" in memory
    assert "BeichenTableFields.readMemoryZonesEditor" in memory


def test_rendered_native_ui_bundle_is_valid_javascript(tmp_path: Path) -> None:
    application = BeichenApplication(
        project_root=tmp_path,
        maintenance_config=LLMCoreMaintenanceConfig(enabled=False),
    )
    frontend = application.create_native_frontend(port=0, access_token="a" * 64)
    try:
        for route in ("/settings", "/hub", "/channels", "/sequence", "/xingshi"):
            html = frontend._page(route)  # noqa: SLF001
            start = html.index("<script>") + len("<script>")
            end = html.index("</script>", start)
            script = tmp_path / f"{route.strip('/').replace('/', '_') or 'home'}.js"
            script.write_text(html[start:end], encoding="utf-8")
            subprocess.run(
                ["node", "--check", str(script)],
                check=True,
                capture_output=True,
                text=True,
            )
    finally:
        frontend.stop()
        application.stop()


def test_automation_system_page_executes_its_initial_read(tmp_path: Path) -> None:
    root = Path(native_frontend.__file__).with_name("native_ui")
    harness = tmp_path / "automation-initial-load.js"
    harness.write_text(
        """
const calls=[];
const v3View='automation-system',embedded=false,DEFAULT_PAGE_SIZE=20;
const elements=new Map();
const element=()=>({innerHTML:'',textContent:'',className:'',disabled:false,checked:false,
  querySelectorAll:()=>[],querySelector:()=>element(),addEventListener:()=>{}});
const app=element();
const byId=id=>{if(!elements.has(id))elements.set(id,element());return elements.get(id)};
const escapeHtml=value=>String(value??'');
const refreshToolbarMarkup=()=>'<div></div>';
const renderPager=()=>{};
const createRefreshController=()=>({bind:()=>{}});
const mountV3PageFrame=()=>{};
const api=async url=>{calls.push(url);return {items:[],total:0,page:1,page_size:20,
  module_health:{},free_plan_request_policy:{}}};
const jsonBody=value=>value;
const xingshiFormalHostRequest=async()=>{throw new Error('unexpected bridge call')};
"""
        + (root / "automation.js").read_text(encoding="utf-8")
        + """
loadAutomation().then(()=>{
  if(calls.length!==1||calls[0]!=='/api/automation?board=system&page=1&page_size=20')
    throw new Error('automation initial read missing: '+JSON.stringify(calls));
}).catch(error=>{console.error(error);process.exitCode=1});
""",
        encoding="utf-8",
    )
    subprocess.run(
        ["node", str(harness)],
        check=True,
        capture_output=True,
        text=True,
    )


def test_formal_table_reads_exact_records_on_demand_and_reduces_oversized_pages(
    tmp_path: Path,
) -> None:
    root = Path(native_frontend.__file__).with_name("native_ui")
    harness = tmp_path / "formal-table-exact-read.cjs"
    harness.write_text(
        """
const calls=[];
let firstQuery=true;
globalThis.crypto = require('node:crypto').webcrypto;
const escapeHtml=value=>String(value??'');
const xingshiFormalHostRequest=async(action,payload)=>{
  calls.push({action,payload});
  if(action==='business_query'){
    if(firstQuery){firstQuery=false;throw new Error('xingshi.formal.business_page_exceeds_output_budget')}
    return {dataset:'event_records',records:[{record_id:'EVENT_1',modified_at:'2026-09-05T00:00:00Z',summary:'PREVIEW'}],total:30,page_complete:true};
  }
  if(action==='business_get'){
    const exact={record_id:'EVENT_1',modified_at:'2026-09-05T00:00:00Z',summary:'FULL',notes:'PRESERVED',source_refs:['MEM_1']};
    const chunk_text=JSON.stringify(exact),bytes=Buffer.byteLength(chunk_text);
    return {dataset:'event_records',record_id:payload.record_id,modified_at:payload.modified_at,byte_offset:0,
      chunk_text,chunk_bytes:bytes,total_bytes:bytes,next_offset:null,
      mutation_capabilities:{schema_version:1,allowed_actions:['update','delete'],denied_actions:{}}};
  }
  throw new Error('unexpected action '+action);
};
"""
        + (root / "pagination.js").read_text(encoding="utf-8")
        + (root / "formal-tables.js").read_text(encoding="utf-8")
        + """
(async()=>{
  for(const dataset of ['weekly_journals','monthly_journals','yearly_journals']){
    if(XINGSHI_TABLE_DEFINITIONS[dataset].create!==false)
      throw new Error(dataset+' unexpectedly exposes create');
  }
  const numberField=renderXingshiScalarField({score:25},'score','number');
  const weekField=renderXingshiScalarField({occurred_week:'2026-W36'},'occurred_week','text');
  const bodyField=renderXingshiScalarField({content:'body'},'content','text');
  if(!numberField.includes('type="number"')||!numberField.includes('step="1"')||!numberField.includes('min="1"')||!numberField.includes('max="100"'))
    throw new Error('numeric field is not compact numeric input');
  if(!weekField.includes('type="text"')||weekField.includes('<textarea'))
    throw new Error('week field is not a single-line input');
  if(!bodyField.includes('<textarea'))throw new Error('long content lost textarea editor');
  const page={page:2,pageSize:20};
  const loaded=await queryXingshiPageAdaptive('event_records',page,null);
  if(page.page!==3||page.pageSize!==10)throw new Error('page anchor was not preserved: '+JSON.stringify(page));
  const queries=calls.filter(item=>item.action==='business_query');
  if(queries.length!==2||queries[1].payload.offset!==20||queries[1].payload.limit!==10)
    throw new Error('adaptive query skipped records: '+JSON.stringify(queries));
  if(!loaded.adjustmentNotice.includes('已调整每页条数为 10'))throw new Error('missing adjustment notice');
  if(calls.some(item=>item.action==='business_get'))throw new Error('summary query eagerly read full bodies');
  const preview=loaded.result.records[0];
  const exact=await readXingshiBusinessRecord('event_records',preview.record_id,preview.modified_at);
  if(exact.summary!=='FULL'||exact.notes!=='PRESERVED'||exact.source_refs[0]!=='MEM_1')
    throw new Error('preview was not replaced by exact record: '+JSON.stringify(exact));
  let rejected=false;
  try{await readXingshiBusinessRecord('event_records','EVENT_2',null)}
  catch(error){rejected=String(error.message).includes('拒绝显示编辑控件')}
  if(!rejected)throw new Error('record without exact locator became editable');
})().catch(error=>{console.error(error);process.exitCode=1});
""",
        encoding="utf-8",
    )
    subprocess.run(
        ["node", str(harness)],
        check=True,
        capture_output=True,
        text=True,
    )


def test_formal_table_and_notebook_save_handlers_preserve_other_row_drafts(
    tmp_path: Path,
) -> None:
    root = Path(native_frontend.__file__).with_name("native_ui")
    tables = (root / "formal-tables.js").read_text(encoding="utf-8")
    dialogs = (root / "formal-table-dialogs.js").read_text(encoding="utf-8")
    harness = tmp_path / "formal-draft-save-behavior.js"
    harness.write_text(
        tables
        + """
(async()=>{
  let rows=[
    {id:'first',value:'first draft',dirty:true},
    {id:'second',value:'second unsaved draft',dirty:true},
  ];
  const savedRow=rows[0];
  const authority=new Map([['first','first old'],['second','second old']]);
  const captureOtherDrafts=row=>rows
    .filter(candidate=>candidate!==row&&candidate.dirty)
    .map(candidate=>({...candidate}));
  const refreshAndRestore=async drafts=>{
    rows=[...authority].map(([id,value])=>({id,value,dirty:false}));
    for(const draft of drafts){
      const row=rows.find(candidate=>candidate.id===draft.id);
      row.value=draft.value;
      row.dirty=true;
    }
  };
  await runXingshiPreservingSave({
    savedRow,
    captureOtherDrafts,
    commit:async()=>{authority.set('first','first saved');return {ok:true}},
    refreshAndRestore,
  });
  if(rows[0].value!=='first saved'||rows[0].dirty)
    throw new Error('saved row did not use authoritative readback');
  if(rows[1].value!=='second unsaved draft'||!rows[1].dirty)
    throw new Error('other dirty row was lost after successful save');

  rows[0].value='failed first draft';
  rows[0].dirty=true;
  const beforeFailure=JSON.stringify(rows);
  let refreshed=false;
  try{
    await runXingshiPreservingSave({
      savedRow:rows[0],
      captureOtherDrafts,
      commit:async()=>{throw new Error('save rejected')},
      refreshAndRestore:async drafts=>{refreshed=true;await refreshAndRestore(drafts)},
    });
    throw new Error('failed save unexpectedly resolved');
  }catch(error){
    if(error.message!=='save rejected')throw error;
  }
  if(refreshed||JSON.stringify(rows)!==beforeFailure)
    throw new Error('failed save cleared or rewrote drafts');

})().catch(error=>{console.error(error);process.exitCode=1});
""",
        encoding="utf-8",
    )
    subprocess.run(
        ["node", str(harness)],
        check=True,
        capture_output=True,
        text=True,
    )

    assert (tables + dialogs).count("runXingshiPreservingSave") >= 3
    assert "提示词读取失败：" in tables


def test_pager_and_refresh_controller_handle_rerender_and_sync_errors(
    tmp_path: Path,
) -> None:
    root = Path(native_frontend.__file__).with_name("native_ui")
    harness = tmp_path / "pagination-refresh-behavior.js"
    harness.write_text(
        """
const v3View='refresh-contract';
const location={pathname:'/settings',search:'',reload:()=>{}};
const document={hidden:false};
const window={addEventListener:()=>{}};
const sessionStorage={getItem:()=>null,setItem:()=>{}};
const escapeHtml=value=>String(value??'');
let nextTimer=1;
const timers=new Map();
const setInterval=callback=>{const id=nextTimer++;timers.set(id,callback);return id};
const clearInterval=id=>timers.delete(id);
const control=()=>({value:'',checked:false,disabled:false,textContent:'',onclick:null,onchange:null,onkeydown:null});
const refreshHost=()=>{
  const controls={
    '[data-refresh-now]':control(),
    '[data-auto-refresh]':control(),
    '[data-refresh-seconds]':control(),
    '[data-refresh-state]':control(),
  };
  return {controls,querySelector:selector=>controls[selector]||null};
};
"""
        + (root / "pagination.js").read_text(encoding="utf-8")
        + """
(async()=>{
  let refreshCount=0;
  const first=refreshHost();
  createRefreshController({refresh:async()=>{refreshCount++}}).bind(first);
  first.controls['[data-auto-refresh]'].checked=true;
  first.controls['[data-refresh-seconds]'].value='17';
  first.controls['[data-auto-refresh]'].onchange();
  if(timers.size!==1)throw new Error('first auto refresh did not create one timer');

  const second=refreshHost();
  createRefreshController({refresh:async()=>{throw new Error('network down')}}).bind(second);
  if(timers.size!==1)throw new Error('rerender left multiple timers: '+timers.size);
  if(!second.controls['[data-auto-refresh]'].checked||second.controls['[data-refresh-seconds]'].value!=='17')
    throw new Error('rerender did not preserve visible refresh state');
  await [...timers.values()][0]();
  await Promise.resolve();
  if(!second.controls['[data-refresh-state]'].textContent.includes('network down'))
    throw new Error('automatic refresh rejection was not visible');
  second.controls['[data-auto-refresh]'].checked=false;
  second.controls['[data-auto-refresh]'].onchange();
  if(timers.size!==0)throw new Error('turning off auto refresh left a timer');

  const pagerControls={
    '[data-page-size]':control(),
    '[data-page-prev]':control(),
    '[data-page-next]':control(),
    '[data-page-number]':control(),
    '[data-page-jump]':control(),
    '[data-page-error]':control(),
  };
  const pagerHost={className:'',innerHTML:'',querySelector:selector=>pagerControls[selector]||null};
  const state={page:2,pageSize:20};
  renderPager(pagerHost,state,80,()=>{throw new Error('请先保存草稿')});
  pagerControls['[data-page-size]'].value='50';
  await pagerControls['[data-page-size]'].onchange({target:{value:'50'}});
  if(state.page!==2||state.pageSize!==20||pagerControls['[data-page-size]'].value!=='20'||pagerControls['[data-page-number]'].value!=='2')
    throw new Error('failed page transition was not restored');
  if(!pagerControls['[data-page-error]'].textContent.includes('请先保存草稿'))
    throw new Error('synchronous dirty guard was not shown');
})().catch(error=>{console.error(error);process.exitCode=1});
""",
        encoding="utf-8",
    )
    subprocess.run(
        ["node", str(harness)],
        check=True,
        capture_output=True,
        text=True,
    )


def test_sequence_home_builds_real_nested_package_tree(tmp_path: Path) -> None:
    root = Path(native_frontend.__file__).with_name("native_ui")
    harness = tmp_path / "sequence-tree-behavior.js"
    harness.write_text(
        """
const escapeHtml=value=>String(value??'');
const DEFAULT_PAGE_SIZE=20;
const embedded=false;
"""
        + (root / "sequence.js").read_text(encoding="utf-8")
        + """
const value={tool_system:{registry:{
  packages:[
    {package_id:'root',parent_package_id:null,display_name:'根行为',description:'root'},
    {package_id:'child',parent_package_id:'root',display_name:'子行为',description:'child'},
  ],
  tools:[
    {capability_id:'cap.child',llm_name:'child_tool',package_id:'child',behavior_path:['根行为','子行为','child_tool'],description:'needle capability'},
    {capability_id:'cap.core',llm_name:'core_tool',package_id:null,behavior_path:[],description:'core'},
  ],
}},protocols:[
  {protocol_id:'protocol.alpha',protocol_name:'Alpha 协议',description:'formal sequence ability',nodes:[{node_id:'start'}],bindings:[]},
]};
const tree=buildSequenceCapabilityTree(value,'');
const root=tree.find(node=>node.id==='root');
if(!root||root.children.length!==1||root.children[0].id!=='child')
  throw new Error('package hierarchy was flattened');
if(root.children[0].tools[0].capability_id!=='cap.child')
  throw new Error('capability was detached from owning package');
if(!tree.some(node=>node.id==='sequence.core'&&node.tools[0].capability_id==='cap.core'))
  throw new Error('unassigned real capability was dropped');
if(!tree.some(node=>node.id==='sequence.protocols'&&node.protocols[0].protocol_id==='protocol.alpha'))
  throw new Error('sequence protocol was omitted or flattened into an ordinary tool');
const filtered=buildSequenceCapabilityTree(value,'needle');
const filteredRoot=filtered.find(node=>node.id==='root');
if(!filteredRoot||filteredRoot.children[0].tools[0].behavior_path.length!==3)
  throw new Error('search did not retain ancestors and behavior path');
if(countSequenceTreeCapabilities(filteredRoot)!==1)
  throw new Error('tree capability count is not recursive');
""",
        encoding="utf-8",
    )
    subprocess.run(
        ["node", str(harness)],
        check=True,
        capture_output=True,
        text=True,
    )


def test_xingshi_navigation_leaf_dataset_map_matches_formal_query_contract(
    tmp_path: Path,
) -> None:
    root = Path(native_frontend.__file__).with_name("native_ui")
    harness = tmp_path / "xingshi-dataset-map.js"
    harness.write_text(
        (root / "formal-tables.js").read_text(encoding="utf-8")
        + """
const expected={
  'xingshi-memory-formal':'formal_memory',
  'xingshi-memory-events':'event_records',
  'xingshi-cognition-long':'cognition_records',
  'xingshi-cognition-week':'weekly_journals',
  'xingshi-cognition-month':'monthly_journals',
  'xingshi-cognition-year':'yearly_journals',
  'xingshi-social-people':'relationship_records',
  'xingshi-social-relationships':'social_organizations',
  'xingshi-social-index':'relationship_account_bindings',
  'xingshi-temporary':'temporary_knowledge',
};
if(JSON.stringify(XINGSHI_VIEW_DATASETS)!==JSON.stringify(expected))
  throw new Error('navigation leaf dataset map drifted');
""",
        encoding="utf-8",
    )
    subprocess.run(
        ["node", str(harness)],
        check=True,
        capture_output=True,
        text=True,
    )
    store = (
        Path(__file__).resolve().parents[2]
        / "crates"
        / "yichen-xingshi-runtime"
        / "src"
        / "store.rs"
    ).read_text(encoding="utf-8")
    for dataset in (
        "formal_memory",
        "event_records",
        "cognition_records",
        "weekly_journals",
        "monthly_journals",
        "yearly_journals",
        "relationship_records",
        "social_organizations",
        "relationship_account_bindings",
        "temporary_knowledge",
    ):
        assert f'"{dataset}"' in store
