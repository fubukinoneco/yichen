from pathlib import Path
import subprocess

from core.beichen_hub import native_frontend


def test_personality_save_refreshes_bootstrap_without_bypassing_cas(tmp_path: Path) -> None:
    root = Path(native_frontend.__file__).with_name("native_ui")
    harness = tmp_path / "personality-save.cjs"
    source = r"""
const assert = require('node:assert/strict');
const v3View='model-home', DEFAULT_PAGE_SIZE=20;
const embedded=false,window={addEventListener:()=>{}};
window.parent=window;
const elements=new Map();
const byId=id=>{
  if(!elements.has(id)) {
    const label={hidden:false};
    elements.set(id, {value:'',innerHTML:'',textContent:'',checked:false,hidden:false,
      disabled:false,isConnected:true,className:'',querySelectorAll:()=>[],
      removeAttribute(name){delete this[name];},
      setAttribute(name,value){this[name]=String(value);},
      closest:selector=>selector==='label'?label:null});
  }
  return elements.get(id);
};
const app={innerHTML:'',querySelectorAll:()=>[],querySelector:selector=>selector.startsWith('#')?byId(selector.slice(1)):null},
  document={querySelectorAll:()=>[]};
const escapeHtml=value=>String(value??'');
const routeValue=value=>JSON.stringify([value.channel_id,value.model_id]);
const parseRouteValue=JSON.parse,routeLabel=value=>value.model_id;
const jsonBody=value=>value;
const ensureV3RefreshToolbar=()=>{},mountV3PageFrame=()=>{};
const mountBeichenPrimarySearch=()=>{};
const route={channel_id:'chat',model_id:'chosen',selectable:true};
const settings={roles:{},role_routes:{primary_chat:[route]}};
const ready=(revision=1)=>({status:'ready',failure_reason:null,revision,
  user_max_concurrency:1,binding:{channel_id:'chat',model_id:'original'},routes:[route]});
const unavailable=(revision=1)=>({...ready(revision),status:'unavailable',
  failure_reason:'route_unavailable'});
const missing={status:'missing',failure_reason:'file_missing',revision:0,
  user_max_concurrency:1,routes:[route]};
let reads=[],writes=[],events=[],latest=null,rejectPost=false;
const api=async(url,body)=>{
  events.push([url,body?'POST':'GET']);
  if(url==='/api/llm/channels')return {channels:[]};
  if(url==='/api/settings')return settings;
  assert.equal(url,'/api/module01/settings');
  if(!body) {
    if(reads.length)latest=structuredClone(reads.shift());
    return structuredClone(latest);
  }
  writes.push(body);
  if(rejectPost)throw new Error('revision_conflict');
  latest={...latest,personality_model:{...ready(body.expected_revision+1),binding:route}};
  return {settings:structuredClone(latest),receipt:{receipt_id:'test'}};
};
"""
    source += (root / "model-connection.js").read_text(encoding="utf-8")
    source += (root / "model-local-speech.js").read_text(encoding="utf-8")
    source += (root / "model-channel-editor.js").read_text(encoding="utf-8")
    source += (root / "model.js").read_text(encoding="utf-8")
    source += (root / "persona.js").read_text(encoding="utf-8")
    source += (root / "persona-runtime.js").read_text(encoding="utf-8")
    source += r"""
(async()=>{
  for(const surface of ['home','runtime']) {
    const select=surface==='home'?'rolePrimaryHome':'module01Model';
    const button=surface==='home'?'savePrimaryModel':'saveModule01Model';
    const status=surface==='home'?'primaryModelAction':'module01ModelState';
    const load=surface==='home'?loadForgeChannels:loadModule01RuntimeSettings;
    async function setup(initial,current) {
      elements.clear();writes=[];events=[];rejectPost=false;
      reads=[{revision:7,personality_model:initial},{revision:8,personality_model:current}];
      await load();byId(select).value=routeValue(route);
      if(surface==='home') {
        const html=byId('rolePage').innerHTML;
        assert.doesNotMatch(html,/modelSetupNumber/);
        assert.ok(html.includes('<h3>人格对话模型</h3>'));
        assert.match(html,/保存人格对话模型/);
        assert.match(html,/专用模型与角色控制/);
      }
    }
    for(const [initial,current,expected] of [
      [missing,missing,0],
      [{...missing,revision:null},ready(),1],
      [missing,ready(),1],
      [ready(),ready(),1],
      [ready(),unavailable(),1],
      [unavailable(),unavailable(),1],
      [unavailable(),ready(),1],
    ]) {
      await setup(initial,current);await byId(button).onclick();
      assert.equal(writes.length,1,byId(status).textContent);
      assert.equal(writes[0].expected_revision,expected);
      assert.equal(writes[0].personality_model.user_max_concurrency,1);
      assert.equal(writes[0].personality_model.model_id,'chosen');
      const calls=events.filter(([url])=>url==='/api/module01/settings').map(([,method])=>method);
      assert.deepEqual(calls.slice(0,3),['GET','GET','POST']);
      assert.equal(byId(button).disabled,false);
    }
    for(const [initial,current] of [
      [ready(1),ready(2)], [ready(1),unavailable(2)],
      [unavailable(1),unavailable(2)], [unavailable(1),ready(2)],
    ]) {
      await setup(initial,current);await byId(button).onclick();
      assert.equal(writes.length,0);
      assert.match(byId(status).textContent,/已变化/);
      assert.equal(byId(select).value,routeValue(route));
      await byId(button).onclick();
      assert.equal(writes.length,1,'explicit retry must use refreshed revision');
      assert.equal(writes[0].expected_revision,2);
    }
    for(const invalid of [
      {...missing,revision:null},
      {...missing,failure_reason:'file_disappeared'},
      {...ready(),status:'corrupt',failure_reason:'revision_rollback'},
      {...ready(),status:'unreadable',revision:null},
      {...unavailable(),failure_reason:null},
      {...unavailable(),failure_reason:'file_disappeared'},
      {...unavailable(),revision:0},
      {...unavailable(),revision:'1'},
      {...ready(),revision:0}, {...ready(),revision:'1'},
      {...ready(),revision:Number.MAX_SAFE_INTEGER+1},
      {...ready(),user_max_concurrency:null},
    ]) {
      await setup(missing,invalid);await byId(button).onclick();
      assert.equal(writes.length,0,'unsafe state must not reach POST');
      assert.equal(byId(button).disabled,false);
      assert.equal(byId(select).value,routeValue(route));
    }
    await setup(missing,ready());rejectPost=true;await byId(button).onclick();
    assert.equal(writes.length,1,'CAS conflict must not auto-retry a mutation');
    assert.match(byId(status).textContent,/revision_conflict/);
    assert.equal(byId(select).value,routeValue(route));
  }
})().catch(error=>{console.error(error);process.exitCode=1});
"""
    harness.write_text(source, encoding="utf-8")
    completed = subprocess.run(["node", str(harness)], capture_output=True, text=True)
    assert completed.returncode == 0, completed.stdout + completed.stderr
