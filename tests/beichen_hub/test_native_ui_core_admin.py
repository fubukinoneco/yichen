from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess

import pytest

from core.beichen_hub import native_frontend


UI = Path(native_frontend.__file__).with_name("native_ui")


def test_beichen_core_switch_has_one_persona_entry_and_explicit_risk_boundaries() -> None:
    persona = (UI / "persona.js").read_text(encoding="utf-8")
    governance = (UI / "governance.js").read_text(encoding="utf-8")
    assert 'id="personaCoreAdmin"' in persona
    assert persona.count('id="rootSwitchEnabled"') == 1
    assert 'id="rootSwitchEnabled"' not in governance
    assert "root_set_beichen_core" not in governance
    assert "root_force_add_core_admin" in governance
    assert "root_set_tool_auto_approve" in governance
    for text in (
        "AI \u4eba\u683c\u81ea\u6211\u8ba4\u77e5\u4e0e\u81ea\u6211\u8fed\u4ee3\u7684\u5b9e\u9a8c\u6027\u64cd\u4f5c\uff0c\u8bf7\u8c28\u614e\u5bf9\u5f85",
        "\u6f5c\u5728\u6b63\u9762\u4f5c\u7528",
        "\u98ce\u9669\u4e0e\u8d1f\u9762\u5f71\u54cd",
        "\u4e0d\u6539\u53d8\u5f53\u524d\u767b\u5f55\u8eab\u4efd",
        "\u4e0d\u662f\u65e0\u9650\u6743\u9650",
        "\u81ea\u6211\u8fed\u4ee3\u4e0d\u4fdd\u8bc1\u6b63\u5411\u3001\u7a33\u5b9a\u6216\u53ef\u9884\u6d4b",
        "\u5173\u95ed\u4e0d\u4f1a\u64a4\u9500\u5df2\u53d1\u751f\u7684\u4fee\u6539",
    ):
        assert text in persona
    assert 'beichenGovernanceHostRequest("beichen_core_status", {})' in persona
    assert 'beichenGovernanceHostRequest("root_set_beichen_core", {' in persona
    assert "password.value = \"\";" in persona


def test_persona_core_controller_reads_real_state_and_preserves_failure_contracts(tmp_path: Path) -> None:
    source = (UI / "persona.js").read_text(encoding="utf-8")
    harness = "const source = " + json.dumps(source) + ";\n" + r"""
const assert = require('node:assert/strict'), vm = require('node:vm');
const elements = new Map();
class Element {
  constructor() { this.value=''; this.checked=false; this.disabled=false; this.textContent=''; this.isConnected=true; }
  set innerHTML(html) {
    this.html=html;
    for(const match of html.matchAll(/\bid="([^"]+)"/g)) elements.set(match[1], new Element());
  }
  get innerHTML() { return this.html || ''; }
}
const byId=id=>elements.get(id), calls=[];
let stored=false, revision=1, readError=null, saveError=null, deferredRead=null, deferredSave=null;
const context={window:{addEventListener(){}},byId,beichenGovernanceHostRequest:async(action,payload)=>{
  calls.push({action,payload:structuredClone(payload)});
  if(action==='beichen_core_status') {
    assert.deepEqual(Object.keys(payload), []);
    if(deferredRead) return await deferredRead;
    if(readError instanceof Error) throw readError;
    return readError || {enabled:stored,governance_revision:revision};
  }
  assert.equal(action,'root_set_beichen_core');
  assert.deepEqual(Object.keys(payload).sort(), ['enabled','password','reason','voter_person_id']);
  if(deferredSave) await deferredSave;
  if(saveError && saveError!=='timeout_after_apply') throw new Error(saveError);
  stored=payload.enabled; revision++;
  if(saveError) throw new Error('beichen.governance_desktop_host_timeout');
  return {governance_revision:revision};
}};
vm.runInNewContext(source+'\nglobalThis.load=loadPersonaCoreAdminSettings;',context);
const mutations=()=>calls.filter(call=>call.action==='root_set_beichen_core');
const state=()=>byId('rootSetBeichenCoreState').textContent;
const choose=enabled=>{byId('rootSwitchEnabled').checked=enabled;byId('rootSwitchEnabled').onchange();};
const credentials=()=>{
  byId('rootSwitchVoterPid').value=' PID_FIXTURE ';
  byId('rootSwitchPassword').value='fixture-only-password';
  byId('rootSwitchReason').value=' fixture-only-reason ';
};
async function setup(enabled=false, invalidRead=null) {
  elements.clear();calls.length=0;stored=enabled;revision=1;readError=invalidRead;saveError=null;
  deferredRead=null;deferredSave=null;
  const persona=new Element();persona.value='unsaved personality';elements.set('personality',persona);
  const host=new Element();await context.load(host);return host;
}
(async()=>{
  for(const enabled of [true,false]) {
    await setup(enabled);
    assert.equal(byId('rootSwitchEnabled').checked,enabled);
    assert.equal(byId('rootSwitchEnabled').disabled,false);
    assert.equal(byId('rootSetBeichenCore').disabled,true);
    assert.equal(calls.length,1);assert.equal(mutations().length,0);
  }
  await setup();choose(true);
  await byId('rootSetBeichenCore').onclick();
  assert.equal(mutations().length,0);assert.match(state(),/\u672a\u4fdd\u5b58/);
  credentials();saveError='governance_credential.authentication_failed';
  await byId('rootSetBeichenCore').onclick();
  assert.equal(mutations().length,1);assert.match(state(),/\u672a\u4fdd\u5b58/);
  assert.equal(byId('rootSwitchPassword').value,'');
  assert.equal(byId('rootSwitchEnabled').checked,true);
  assert.equal(byId('rootSetBeichenCore').disabled,false);
  assert.equal(byId('rootSwitchVoterPid').value,' PID_FIXTURE ');
  saveError=null;credentials();await byId('rootSetBeichenCore').onclick();
  assert.equal(stored,true);assert.equal(mutations().length,2);
  assert.equal(mutations().at(-1).payload.voter_person_id,'PID_FIXTURE');
  assert.equal(mutations().at(-1).payload.reason,'fixture-only-reason');
  assert.equal(byId('rootSwitchPassword').value,'');
  assert.equal(byId('rootSetBeichenCore').disabled,true);
  assert.match(state(),/\u56de\u8bfb\u786e\u8ba4/);
  assert.equal(byId('personality').value,'unsaved personality');
  choose(false);credentials();await byId('rootSetBeichenCore').onclick();
  assert.equal(stored,false);assert.equal(mutations().at(-1).payload.enabled,false);
  assert.equal(byId('rootSwitchEnabled').checked,false);
  await setup();choose(true);credentials();saveError='timeout_after_apply';
  await byId('rootSetBeichenCore').onclick();
  assert.equal(mutations().length,1);assert.equal(stored,true);
  assert.equal(byId('rootSwitchEnabled').checked,true);
  assert.equal(byId('rootSwitchEnabled').disabled,true);
  assert.equal(byId('rootSetBeichenCore').disabled,true);
  assert.match(state(),/\u5c1a\u672a\u786e\u8ba4/);
  await byId('rootSetBeichenCore').onclick();assert.equal(mutations().length,1);
  await byId('refreshPersonaCoreAdmin').onclick();
  assert.equal(mutations().length,1);assert.equal(byId('rootSwitchEnabled').disabled,false);
  assert.equal(byId('rootSetBeichenCore').disabled,true);
  for(const invalid of [new Error('status_unavailable'),{enabled:'false',governance_revision:1},
    {enabled:false,governance_revision:0},{enabled:false,governance_revision:'1'}]) {
    await setup(false,invalid);
    assert.equal(byId('rootSwitchEnabled').disabled,true);
    assert.equal(byId('rootSetBeichenCore').disabled,true);
    await byId('rootSetBeichenCore').onclick();assert.equal(mutations().length,0);
  }
  await setup();choose(true);credentials();readError=new Error('readback_unavailable');
  await byId('rootSetBeichenCore').onclick();
  assert.equal(stored,true);assert.equal(byId('rootSwitchEnabled').checked,true);
  assert.equal(byId('rootSwitchPassword').value,'');
  assert.match(state(),/\u5df2\u63d0\u4ea4.*\u56de\u8bfb\u672a\u786e\u8ba4/);
  await byId('rootSetBeichenCore').onclick();assert.equal(mutations().length,1);
  readError=null;await byId('refreshPersonaCoreAdmin').onclick();assert.equal(mutations().length,1);
  await setup();choose(true);credentials();
  let resolveSave;deferredSave=new Promise(resolve=>{resolveSave=resolve;});
  const pending=byId('rootSetBeichenCore').onclick();
  await byId('rootSetBeichenCore').onclick();
  assert.equal(mutations().length,1);
  for(const id of ['rootSwitchEnabled','rootSwitchVoterPid','rootSwitchPassword','rootSwitchReason'])
    assert.equal(byId(id).disabled,true);
  resolveSave();await pending;assert.equal(mutations().length,1);
  let resolveRead;deferredRead=new Promise(resolve=>{resolveRead=resolve;});
  const detached=new Element(), loading=context.load(detached);
  const oldInput=byId('rootSwitchEnabled');detached.isConnected=false;
  resolveRead({enabled:true,governance_revision:8});await loading;
  assert.equal(oldInput.checked,false);
  const departed=await setup();choose(true);credentials();
  deferredSave=new Promise(resolve=>{resolveSave=resolve;});
  const saving=byId('rootSetBeichenCore').onclick();departed.isConnected=false;
  resolveSave();await saving;
  assert.equal(calls.filter(call=>call.action==='beichen_core_status').length,1);
  console.log('persona-core-controller-ok');
})().catch(error=>{console.error(error.stack||error);process.exitCode=1});
"""
    script = tmp_path / "persona-core-controller.cjs"
    script.write_text(harness, encoding="utf-8")
    result = subprocess.run(["node", str(script)], capture_output=True, text=True, timeout=30)
    assert result.returncode == 0, result.stdout + result.stderr
    assert "persona-core-controller-ok" in result.stdout


def test_persona_core_settings_browser_fixture_fits_and_saves_independently(tmp_path: Path) -> None:
    css = "\n".join((UI / name).read_text(encoding="utf-8") for name in (
        "shell.css", "canvas.css", "components.css", "xingshi.css", "chat.css",
        "governance.css", "table-fields.css", "responsive.css", "v3.css",
        "settings-foundation.css", "settings-content.css",
    ))
    persona = (UI / "persona.js").read_text(encoding="utf-8")
    html = """<!doctype html><html><head><meta name="viewport" content="width=device-width,initial-scale=1"><style>""" + css + """</style></head>
<body class="settings-standard" data-embedded="true"><main><div id="app" class="v3PageContent settings-page"></div></main><script>
const app=document.getElementById('app'),byId=id=>document.getElementById(id),embedded=true;
const escapeHtml=value=>String(value??'').replaceAll('&','&amp;').replaceAll('<','&lt;').replaceAll('"','&quot;');
let fixtureEnabled=false,fixtureRevision=1;window.fixtureCalls=[];
const api=async path=>{
  if(path.startsWith('/api/hub/prompts'))return {state:'available',source:'configuration',content:'Fixture prompt'};
  if(path==='/api/hub/settings?include_prompt_preview=false')return {basic_persona_revision:'a'.repeat(64),
    appearance:{ai_name:'Fixture AI',avatar_data_url:null},persona:{personality:'Fixture persona',work_modes:[{mode_id:1,title:'Default',prompt:''}]}};
  throw Error('fixture-only API rejected '+path);
};
const beichenSettingsHostRequest=async(action,payload)=>{
  if(action==='work_mode_read')return {scope_key:'native:fixture',target_work_mode_id:1};
  if(action==='prompt_read')return {state:'available',source:payload.source,content:'Fixture prompt'};
  throw Error('fixture-only settings bridge rejected '+action);
};
const beichenGovernanceHostRequest=async(action,payload)=>{
  window.fixtureCalls.push({action,keys:Object.keys(payload),enabled:payload.enabled});
  if(action==='beichen_core_status')return {enabled:fixtureEnabled,governance_revision:fixtureRevision};
  if(action==='root_set_beichen_core'){fixtureEnabled=payload.enabled;return {governance_revision:++fixtureRevision};}
  throw Error('fixture-only governance bridge rejected '+action);
};
""" + persona + """
loadHub().then(()=>{window.uiReady=true;}).catch(error=>{window.uiError=error.message;});
</script></body></html>"""
    harness = "const html=" + json.dumps(html) + ";\n" + r"""
const assert=require('node:assert/strict');
let chromium;
try { ({chromium}=require(process.env.YICHEN_PLAYWRIGHT_PACKAGE || 'playwright')); }
catch(error) { if(error.code==='MODULE_NOT_FOUND') {console.log('browser_dependency_unavailable');process.exit(77);} throw error; }
(async()=>{
  const browser=await chromium.launch({headless:true,...(process.env.YICHEN_CHROMIUM_PATH?{executablePath:process.env.YICHEN_CHROMIUM_PATH}:{})});
  try {
    const page=await browser.newPage(),errors=[];
    page.on('pageerror',error=>errors.push(error.message));
    await page.route('**/*',route=>route.abort());
    for(const width of [1280,620,420]) {
      await page.setViewportSize({width,height:1100});
      await page.setContent('<html><body style="margin:0"><iframe style="width:100vw;height:100vh;border:0"></iframe></body></html>');
      const frame=page.frames().find(candidate=>candidate.parentFrame()===page.mainFrame());
      assert.ok(frame);
      await frame.setContent(html);
      await frame.waitForFunction(()=>window.uiReady || window.uiError);
      assert.equal(await frame.evaluate(()=>window.uiError),undefined);
      assert.equal(await frame.locator('#rootSwitchEnabled').count(),1);
      assert.equal(await frame.locator('#rootSwitchEnabled').isChecked(),false);
      assert.equal(await frame.evaluate(()=>window.fixtureCalls.length),1);
      assert.equal(await frame.evaluate(()=>document.documentElement.scrollWidth<=innerWidth+1),true);
      const section=frame.locator('#personaCoreAdmin');
      await section.evaluate(host=>host.scrollIntoView({block:'start'}));
      const saveVisible=await frame.locator('#rootSetBeichenCore').evaluate(button=>{
        const rect=button.getBoundingClientRect();
        const hit=document.elementFromPoint(rect.left+rect.width/2,rect.top+rect.height/2);
        return hit===button || button.contains(hit);
      });
      assert.equal(saveVisible,true,'the independent save must not be covered by the persona footer');
      const overflow=await section.evaluate(host=>{
        const bounds=host.getBoundingClientRect();
        return [...host.querySelectorAll('h3,h4,p,label,input,textarea,button,.status')].filter(element=>{
          const rect=element.getBoundingClientRect();return rect.width && (rect.left<bounds.left-1 || rect.right>bounds.right+1);
        }).map(element=>element.id || element.tagName);
      });
      assert.deepEqual(overflow,[]);
      await section.screenshot({path:process.argv[2]+'/persona-core-'+width+'.png'});
      if(width===420) {
        await frame.locator('#personality').fill('Unsaved fixture persona');
        await frame.locator('#rootSwitchEnabled').check();
        await frame.locator('#rootSwitchVoterPid').fill('PID_FIXTURE');
        await frame.locator('#rootSwitchPassword').fill('fixture-only-password');
        await frame.locator('#rootSwitchReason').fill('fixture-only-reason');
        await frame.locator('#rootSetBeichenCore').click();
        await frame.waitForFunction(()=>document.getElementById('rootSetBeichenCoreState').textContent.includes('\u56de\u8bfb\u786e\u8ba4'));
        assert.equal(await frame.locator('#rootSwitchEnabled').isChecked(),true);
        assert.equal(await frame.locator('#rootSwitchPassword').inputValue(),'');
        assert.equal(await frame.locator('#personality').inputValue(),'Unsaved fixture persona');
        assert.deepEqual(await frame.evaluate(()=>window.fixtureCalls.map(call=>call.action)),['beichen_core_status','root_set_beichen_core','beichen_core_status']);
      }
    }
    assert.deepEqual(errors,[]);console.log('persona-core-browser-ok');
  } finally { await browser.close(); }
})().catch(error=>{console.error(error.stack||error);process.exitCode=1});
"""
    script = tmp_path / "persona-core-browser.cjs"
    script.write_text(harness, encoding="utf-8")
    result = subprocess.run(
        ["node", str(script), str(tmp_path)], capture_output=True, text=True,
        timeout=60, env=os.environ.copy(),
    )
    if result.returncode == 77:
        pytest.skip("Playwright is not available; browser fixture was not executed")
    assert result.returncode == 0, result.stdout + result.stderr
    assert "persona-core-browser-ok" in result.stdout
