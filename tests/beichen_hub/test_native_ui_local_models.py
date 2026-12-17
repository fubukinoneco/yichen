from pathlib import Path
import json
import subprocess

from core.beichen_hub import native_frontend


def test_local_model_pages_lazy_voice_reference_and_error_consumers(tmp_path: Path) -> None:
    source = r"""
const assert=require('node:assert/strict'),vm=require('node:vm');
const checkedDeps=(modes=['cpu_fp32','gpu_fp32','gpu_fp16'])=>({schema_version:1,available:true,modes,missing:[],code:null});
function setup(channels,dependencyCheck=checkedDeps(),hasDesktop=true) {
  const elements=new Map(),calls=[],writes=[],pages=[],hostCalls=[],picks=new Map();
  class Element {
    constructor(id='') {this.id=id;this.children=[];this.ids=[];this._value='';this.isConnected=true;
      this.checked=false;this.disabled=false;this.open=false;this.textContent='';this.className='';}
    get value(){return this._value;} set value(value){this._value=String(value??'');}
    get innerHTML(){return this.html||'';}
    set innerHTML(html){
      this.html=html;this.children=[];
      for(const id of this.ids){const old=elements.get(id);if(old)old.isConnected=false;elements.delete(id);}
      this.ids=[];
      for(const match of html.matchAll(/<[^>]+\bid="([^"]+)"[^>]*>/g)) {
        const el=new Element(match[1]),tag=match[0];
        el.value=tag.match(/\bvalue="([^"]*)"/)?.[1]||'';el.checked=/\bchecked\b/.test(tag);
        const tagName=tag.match(/^<([a-z]+)/i)?.[1];
        if(tagName&&!['input','select'].includes(tagName))el.textContent=html.slice(match.index+tag.length).split('</'+tagName+'>')[0].replace(/<[^>]*>/g,'');
        el.disabled=/\bdisabled\b/.test(tag);elements.set(el.id,el);this.ids.push(el.id);
      }
      for(const match of html.matchAll(/<select[^>]*id="([^"]+)"[^>]*>([\s\S]*?)<\/select>/g)) {
        const options=[...match[2].matchAll(/<option\s+value="([^"]*)"([^>]*)>/g)];
        byId(match[1]).value=(options.find(row=>/\bselected\b/.test(row[2]))||options[0])?.[1]||'';
      }
      for(const match of html.matchAll(/<input[^>]*data-vits-voice="([^"]+)"[^>]*>/g)) {
        const el=new Element();el.dataset={vitsVoice:match[1]};el.checked=/\bchecked\b/.test(match[0]);this.children.push(el);
      }
    }
    querySelectorAll(selector){return selector==='[data-vits-voice]'?this.children:[];}
    querySelector(){return null;} click(){this.clicked=(this.clicked||0)+1;} focus(){}
  }
  const byId=id=>{if(!elements.has(id))elements.set(id,new Element(id));return elements.get(id);};
  const app=new Element('app');
  let catalog={channels:structuredClone(channels),operations:['text_to_speech'],runtime:{channels:{}},sovits_dependencies:dependencyCheck};
  const external=JSON.stringify(channels.find(item=>item.channel_id==='external_tts'));
  const errors={voices:false,directory:false,reference:false,startBefore:false,startLost:false,preparedDone:false,runtimeMissing:false,nativeRejected:false};let reads=0,prepareTask=null;
  class Reader {
    readAsDataURL(file){reads++;this.result='data:audio/wav;base64,'+(file.content||'UklGRg==');queueMicrotask(()=>this.onload());}
  }
  const api=async(url,body)=>{
    calls.push([url,body]);
    if(url==='/api/settings')return {roles:{},role_routes:{}};
    if(url==='/api/module01/settings')return {};
    if(url==='/api/llm/channels') {
      if(body){writes.push(structuredClone(body));catalog.channels=catalog.channels.map(item=>item.channel_id===body.channel_id?{...item,...body}:item);}
      return structuredClone(catalog);
    }
    if(url.startsWith('/api/llm/local-speech/voices?')) {
      if(errors.voices)throw new Error('model.voice_catalog_unavailable');
      const query=new URLSearchParams(url.split('?')[1]),page=Number(query.get('page')),size=Number(query.get('page_size'));
      return {channel_id:query.get('channel_id'),model_id:query.get('model_id'),page,page_size:size,total:174,categories:[],
        voices:Array.from({length:Math.min(size,174-(page-1)*size)},(_,i)=>({voice_id:'speaker-'+((page-1)*size+i),speaker_id:(page-1)*size+i}))};
    }
    if(url==='/api/llm/sovits/open-model-directory') {
      if(errors.directory)throw new Error('model.directory_open_failed');return {opened:true};
    }
    if(url==='/api/llm/sovits/references/import') {
      if(errors.reference)throw new Error('model.reference_format_invalid');
      return {voice_id:body.voice_id,audio:'references/reference-'+'1'.repeat(32)+'.wav',file_name:body.file_name};
    }
    if(url==='/api/llm/sovits/imports') {
      assert.equal(body,undefined,'desktop start never posts selected files to the HTTP endpoint');
      if(prepareTask&&errors.preparedDone) {
        prepareTask={...prepareTask,state:'succeeded',voice_id:'new-voice',inference_verified:false,selected:true};
        const channel=catalog.channels.find(item=>item.channel_id==='gpt_sovits_minimal');
        channel.options.voice='new-voice';
        if(!channel.local_voice_catalog.some(item=>item.voice_id==='new-voice'))channel.local_voice_catalog.push({
          voice_id:'new-voice',label:'Native pair',status:'not_verified',modes:['cpu_fp32','gpu_fp32','gpu_fp16'],
          weights:{gpt:'GPT.ckpt',sovits:'SoVITS.pth'},reference:{}});
      }
      return {tasks:prepareTask?[structuredClone(prepareTask)]:[],recovery_required:false,capabilities:{
        native_pair:{available:!errors.runtimeMissing,code:errors.runtimeMissing?'model.inference_runtime_missing':null},
        chunk_bytes:4,max_weight_bytes:1024**3,max_reference_bytes:8*1024**2}};
    }
    if(url==='/api/llm/sovits/imports/cancel'){prepareTask.state='cancelled';return structuredClone(prepareTask);}
    throw new Error('unexpected API '+url);
  };
  const host=async(action,body)=>{
    assert.equal(action,'sovits_import');hostCalls.push(structuredClone(body));
    if(body.action==='pick'){
      assert.deepEqual(Object.keys(body).sort(),['action','slot']);
      const slot=body.slot, ref=(picks.size+1).toString(16).padStart(32,'0');
      const picked={slot,selection_ref:ref,file_name:{gpt:'GPT.ckpt',sovits:'SoVITS.pth',reference:'pending-reference.wav'}[slot],size_bytes:10};
      picks.set(ref,picked);return structuredClone(picked);
    }
    assert.equal(body.action,'start');
    if(errors.startBefore)throw new Error('admission_failed');
    prepareTask={task_id:'import-'+String(hostCalls.length).padStart(32,'0'),kind:'native_pair',state:errors.nativeRejected?'failed':'copying',
      phase:errors.nativeRejected?'checking_weights':'copying',error:errors.nativeRejected?'model.native_weights_rejected':null,
      files:Object.values(body.selections).map(ref=>{const {selection_ref,...file}=picks.get(ref);return {...file,received_bytes:5};})};
    if(errors.startLost)throw new Error('start_response_lost');
    return structuredClone(prepareTask);
  };
  const context=vm.createContext({api,byId,app,document:{querySelectorAll:()=>[]},v3View:'model-tts',
    DEFAULT_PAGE_SIZE:20,URLSearchParams,FileReader:Reader,console,queueMicrotask,
    beichenSettingsLocalPickerAvailable:()=>hasDesktop,beichenSettingsHostRequest:host,
    setTimeout:callback=>callback,clearTimeout:()=>{},
    escapeHtml:value=>String(value??'').replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c])),
    routeValue:route=>JSON.stringify([route.channel_id,route.model_id]),routeLabel:route=>route.model_id,
    jsonBody:value=>value,ensureV3RefreshToolbar:()=>{},mountV3PageFrame:()=>{},
    normalizePageState:(state,total)=>({...state,pageCount:Math.max(1,Math.ceil(total/state.pageSize)),total}),
    renderPager:(host,state,total,onChange)=>{host.change=onChange;pages.push({host:host.id,total,...state});}
  });
  vm.runInContext(MODEL_SOURCE,context);
  return {load:()=>context.loadForgeChannels(),byId,calls,writes,pages,errors,hostCalls,
    voiceCalls:()=>calls.filter(([url])=>url.startsWith('/api/llm/local-speech/voices?')),
    referenceCalls:()=>calls.filter(([url])=>url==='/api/llm/sovits/references/import'),
    externalUnchanged:()=>assert.equal(JSON.stringify(catalog.channels.find(item=>item.channel_id==='external_tts')),external),
    setHealth:health=>{catalog.runtime.channels.gpt_sovits_minimal=health;},
    setDependencyCheck:value=>{catalog.sovits_dependencies=value;},
    get reads(){return reads;}};
}
const external={channel_id:'external_tts',provider_id:'qwen',adapter:'qwen',channel_role:'tts',enabled:true,
  auth_kind:'bearer',models:[{model_id:'external',operations:['text_to_speech']}],options:{voice:'Cherry'}};
const vits={channel_id:'local_tts',provider_id:'local',adapter:'local_speech',channel_role:'tts',enabled:false,
  models:[{model_id:'vits_aishell3_zh_int8',operations:['text_to_speech'],default_parameters:{voice:'speaker-66'}}],
  options:{num_threads:1,idle_unload_seconds:300,retained:'private setting'}};
const sovits=(base=false)=>({channel_id:'gpt_sovits_minimal',provider_id:'local',adapter:'gpt_sovits_minimal',channel_role:'tts',enabled:false,
  models:[{model_id:'gpt_sovits_minimal_v2proplus',operations:['text_to_speech']}],
  options:{voice:base?'base':'own',mode:'cpu_fp32',speed:1,temperature:1,noise_scale:.5,pause_length:.3,num_threads:4,idle_unload_seconds:300,text_language:'zh',references:{}},
  local_voice_catalog:[{voice_id:base?'base':'own',label:base?'Base':'Own',status:'not_verified',modes:['cpu_fp32'],
    weights:{gpt:'GPT.ckpt',sovits:'SoVITS.pth'},reference:base?{}:{audio:'reference.wav',text:'Synthetic transcript',language:'zh'}}]});
(async()=>{
  let ui=setup([vits,external]);await ui.load();
  assert.match(ui.byId('roleChannelEditor').innerHTML,/<h2>vits_aishell3_zh_int8<\/h2>/);
  assert.doesNotMatch(ui.byId('roleChannelEditor').innerHTML,/id="(apiKey|baseUrl|adapter|channelVoice)"/);
  assert.match(ui.byId('roleChannelList').innerHTML,/vits_aishell3_zh_int8/);
  assert.equal(ui.voiceCalls().length,0,'collapsed voice selector must not fetch');
  ui.byId('vitsVoiceNumber').value='';await ui.byId('vitsVoiceLocate').onclick();
  assert.equal(ui.voiceCalls().length,0,'empty number must not select speaker zero');
  assert.equal(ui.byId('vitsCurrentVoice').textContent,'speaker-66');
  ui.byId('vitsVoiceSelector').open=true;await ui.byId('vitsVoiceSelector').ontoggle();
  assert.equal(ui.voiceCalls().length,1);
  assert.equal(ui.byId('vitsVoiceList').querySelectorAll('[data-vits-voice]').length,20);
  await ui.byId('vitsVoicePager').change({page:2,pageSize:20});
  assert.match(ui.voiceCalls().at(-1)[0],/page=2/);
  assert.equal(ui.byId('vitsVoiceList').querySelectorAll('[data-vits-voice]')[0].dataset.vitsVoice,'speaker-20');
  ui.byId('vitsVoiceNumber').value=173;await ui.byId('vitsVoiceLocate').onclick();
  assert.equal(ui.byId('vitsCurrentVoice').textContent,'speaker-173');
  assert.equal(ui.byId('vitsVoiceList').querySelectorAll('[data-vits-voice]').length,14);
  assert.doesNotMatch(ui.byId('roleChannelEditor').innerHTML,/vitsEnabled|启用模型/);
  await ui.byId('vitsSave').onclick();
  assert.equal(ui.writes.length,1);assert.equal(ui.writes[0].channel_id,'local_tts');
  assert.equal(ui.writes[0].provider_id,'local');assert.equal(ui.writes[0].options.voice,'speaker-173');
  assert.equal(ui.writes[0].options.retained,'private setting');ui.externalUnchanged();
  assert.match(ui.byId('vitsState').textContent,/回读确认/);
  assert.match(ui.byId('roleChannelList').innerHTML.split('data-id="local_tts"')[1].split('</button>')[0],
    /· 已配置 ·/, 'editor readback must update the shared channel catalog, not the status DOM node');
  ui.errors.voices=true;ui.byId('vitsVoiceSelector').open=true;await ui.byId('vitsVoiceSelector').ontoggle();
  assert.match(ui.byId('vitsVoiceState').textContent,/加载失败/);
  ui.errors.voices=false;await ui.byId('vitsVoiceRetry').onclick();
  assert.equal(ui.byId('vitsVoiceState').textContent,'');
  assert.equal(ui.byId('vitsVoiceState').className,'status');

  ui=setup([sovits(),external]);await ui.load();
  assert.match(ui.byId('roleChannelEditor').innerHTML,/打开模型目录/);
  assert.doesNotMatch(ui.byId('roleChannelEditor').innerHTML,/导入模型文件/);
  assert.equal(ui.byId('sovitsReferenceOverride').open,false);
  assert.equal(ui.byId('sovitsUseCustomReference').checked,false);
  assert.equal(ui.byId('sovitsReferenceFields').hidden,true);
  assert.match(ui.byId('sovitsReferenceSummary').textContent,/替换参考（可选）/);
  assert.doesNotMatch(ui.byId('roleChannelEditor').innerHTML,/八个|声库内相对路径|sovitsPackageFile|sovitsPrepareKind|安全转换|CPU INT8|CPU INT4|噪声强度/);
  assert.match(ui.byId('roleChannelEditor').innerHTML,/sovitsGptFile/);
  assert.match(ui.byId('roleChannelEditor').innerHTML,/sovitsWeightFile/);
  assert.match(ui.byId('sovitsWeightsState').textContent,/GPT.ckpt.*SoVITS.pth/);
  assert.match(ui.byId('sovitsReferenceState').textContent,/使用声库自带参考/);
  await ui.byId('sovitsSave').onclick();
  assert.deepEqual(ui.writes[0].options.references,{});
  assert.equal('noise_scale' in ui.writes[0].options,false);
  assert.equal(ui.writes[0].options.top_k,5);assert.equal(ui.writes[0].options.top_p,1);
  ui.errors.directory=true;await ui.byId('sovitsImport').onclick();
  assert.match(ui.byId('sovitsState').textContent,/无法打开模型目录.*model.directory_open_failed/);
  assert.equal(ui.byId('sovitsImport').disabled,false);
  ui.errors.directory=false;await ui.byId('sovitsImport').onclick();
  assert.match(ui.byId('sovitsState').textContent,/已请求打开/);
  assert.equal(ui.byId('sovitsState').className,'status');
  ui.byId('sovitsUseCustomReference').checked=true;ui.byId('sovitsUseCustomReference').onchange();
  assert.equal(ui.byId('sovitsReferenceFields').hidden,false);
  assert.equal(ui.byId('sovitsReferenceText').value,'','replacement must not reuse an unrelated embedded transcript');
  ui.byId('sovitsChooseReference').onclick();assert.equal(ui.byId('sovitsReferenceFile').clicked,1);
  ui.byId('sovitsReferenceFile').oncancel();assert.equal(ui.referenceCalls().length,0);assert.equal(ui.reads,0);
  await ui.byId('sovitsReferenceFile').onchange({target:{files:[{name:'bad.mp3',size:32}]}});
  await ui.byId('sovitsReferenceFile').onchange({target:{files:[{name:'large.wav',size:8*1024*1024+1}]}});
  assert.equal(ui.referenceCalls().length,0);assert.equal(ui.reads,0);
  assert.equal(ui.byId('sovitsChooseReference').disabled,false);
  ui.errors.reference=true;
  await ui.byId('sovitsReferenceFile').onchange({target:{files:[{name:'own.wav',size:32}]}});
  assert.match(ui.byId('sovitsReferenceImportState').textContent,/未确认.*model.reference_format_invalid/);
  assert.equal(ui.byId('sovitsSave').disabled,false);
  ui.errors.reference=false;
  await ui.byId('sovitsReferenceFile').onchange({target:{files:[{name:'own.wav',size:32}]}});
  assert.equal(ui.byId('sovitsUseCustomReference').checked,true);
  assert.equal(ui.byId('sovitsReferenceImportState').className,'status');
  assert.match(ui.byId('sovitsReferenceAudio').value,/^references\/reference-/);
  await ui.byId('sovitsSave').onclick();assert.match(ui.byId('sovitsState').textContent,/同时选择音频并填写/);
  ui.byId('sovitsReferenceText').value='Synthetic replacement transcript';ui.byId('sovitsReferenceText').oninput();
  await ui.byId('sovitsSave').onclick();
  assert.equal(ui.writes.at(-1).options.references.own.audio,'references/reference-'+'1'.repeat(32)+'.wav');
  ui.externalUnchanged();
  ui.byId('sovitsUseCustomReference').checked=false;ui.byId('sovitsUseCustomReference').onchange();
  await ui.byId('sovitsSave').onclick();assert.deepEqual(ui.writes.at(-1).options.references,{});

  ui=setup([sovits(true),external]);await ui.load();
  assert.equal(ui.byId('sovitsReferenceOverride').open,true);
  assert.equal(ui.byId('sovitsReferenceFields').hidden,false);
  await ui.byId('sovitsSave').onclick();assert.equal(ui.writes.length,0);
  await ui.byId('sovitsReferenceFile').onchange({target:{files:[{name:'base.wav',size:32}]}});
  await ui.byId('sovitsSave').onclick();
  assert.equal(ui.writes.length,0);assert.match(ui.byId('sovitsState').textContent,/同时选择音频并填写/);
  ui.byId('sovitsReferenceText').value='Synthetic transcript';ui.byId('sovitsReferenceText').oninput();
  await ui.byId('sovitsSave').onclick();assert.equal(ui.writes.length,1);
  ui.externalUnchanged();

  ui=setup([sovits(),external]);await ui.load();
  const prepareCalls=()=>ui.calls.filter(([url])=>url.startsWith('/api/llm/sovits/imports'));
  assert.equal(prepareCalls().length,0,'collapsed importer must not fetch or read files');
  ui.byId('sovitsPreparePanel').open=true;await ui.byId('sovitsPreparePanel').ontoggle();
  assert.equal(prepareCalls().length,1);assert.equal(ui.byId('sovitsPrepareStart').disabled,true,'both files must be selected before import');
  ui.errors.runtimeMissing=true;await ui.byId('sovitsPrepareRefresh').onclick();
  assert.equal(ui.byId('sovitsPrepareStart').disabled,true);
  assert.match(ui.byId('sovitsPrepareAvailability').textContent,/推理环境未安装.*设置的“依赖”页补全.*重启/);
  const beforeBlocked=prepareCalls().length;
  await ui.byId('sovitsPrepareStart').onclick();
  assert.equal(prepareCalls().length,beforeBlocked);assert.equal(ui.reads,0,'missing runtime must never upload or read files');
  ui.errors.runtimeMissing=false;await ui.byId('sovitsPrepareRefresh').onclick();
  assert.match(ui.byId('sovitsPrepareAvailability').textContent,/独立环境已发现.*实际合成/);
  assert.equal(ui.byId('sovitsPrepareStart').disabled,true);assert.equal(ui.writes.length,0);
  const nativeFiles=async()=>{
    await ui.byId('sovitsGptFile').onclick();
    await ui.byId('sovitsWeightFile').onclick();
  };
  await nativeFiles();
  await ui.byId('sovitsPrepareStart').onclick();
  assert.equal(prepareCalls().filter(([,body])=>body).length,0);
  assert.deepEqual(ui.hostCalls.map(item=>item.action),['pick','pick','start']);
  assert.deepEqual(ui.hostCalls.at(-1),{action:'start',channel_id:'gpt_sovits_minimal',selections:{gpt:'1'.padStart(32,'0'),sovits:'2'.padStart(32,'0')}});
  assert.equal(ui.reads,0,'the renderer never reads selected weight bytes');
  assert.equal(ui.byId('sovitsPrepareStart').disabled,true);assert.equal(ui.byId('sovitsPrepareCancel').disabled,false);
  assert.match(ui.byId('sovitsPrepareState').textContent,/复制本机文件 50%.*离开页面不会停止已提交/);
  ui.errors.preparedDone=true;await ui.byId('sovitsPrepareRefresh').onclick();
  assert.match(ui.byId('sovitsState').textContent,/两权重已安装并持久选中/);
  assert.equal(ui.byId('sovitsVoice').value,'new-voice');assert.equal(ui.writes.length,0);ui.externalUnchanged();
  ui.errors.preparedDone=false;ui.errors.startBefore=true;
  ui.byId('sovitsPreparePanel').open=true;await ui.byId('sovitsPreparePanel').ontoggle();await nativeFiles();
  await ui.byId('sovitsPrepareStart').onclick();
  assert.match(ui.byId('sovitsPrepareState').textContent,/导入未确认.*admission_failed/);
  assert.equal(prepareCalls().filter(([url])=>url.endsWith('/cancel')).length,0);
  assert.equal(ui.byId('sovitsPrepareStart').disabled,false);
  assert.equal(ui.writes.length,0);ui.externalUnchanged();

  ui.errors.startBefore=false;ui.errors.startLost=true;
  const attemptsBeforeLost=ui.hostCalls.filter(item=>item.action==='start').length;
  await ui.byId('sovitsPrepareStart').onclick();
  assert.equal(ui.hostCalls.filter(item=>item.action==='start').length,attemptsBeforeLost+1,'lost start response must not cause a replay');
  assert.equal(prepareCalls().filter(([url])=>url.endsWith('/cancel')).length,0,'lost start response must not auto-cancel a submitted worker');
  assert.match(ui.byId('sovitsPrepareState').textContent,/离开页面不会停止已提交/);
  await ui.byId('sovitsPrepareCancel').onclick();
  assert.match(ui.byId('sovitsPrepareState').textContent,/已取消导入/);
  assert.equal(ui.writes.length,0);ui.externalUnchanged();

  ui=setup([sovits(),external]);await ui.load();
  ui.byId('sovitsPreparePanel').open=true;await ui.byId('sovitsPreparePanel').ontoggle();await nativeFiles();
  ui.errors.nativeRejected=true;
  await ui.byId('sovitsPrepareStart').onclick();
  assert.match(ui.byId('sovitsPendingFilesState').textContent,/本次所选文件导入失败/);
  assert.doesNotMatch(ui.byId('sovitsPendingFilesState').textContent,/尚未导入/);
  assert.match(ui.byId('sovitsPrepareState').textContent,/受限安全读取.*更换/);
  assert.match(ui.byId('sovitsPrepareDiagnosticText').textContent,/model.native_weights_rejected/);
  assert.equal(ui.byId('sovitsPrepareStart').disabled,true);
  const writesBeforeRejectedRetry=ui.hostCalls.filter(item=>item.action==='start').length;
  await ui.byId('sovitsPrepareStart').onclick();
  assert.equal(ui.hostCalls.filter(item=>item.action==='start').length,writesBeforeRejectedRetry);
  await ui.byId('sovitsGptFile').onclick();
  assert.equal(ui.byId('sovitsPrepareStart').disabled,false,'explicit file reselection can retry validation');

  ui=setup([sovits(),external],checkedDeps(),false);await ui.load();
  ui.byId('sovitsPreparePanel').open=true;await ui.byId('sovitsPreparePanel').ontoggle();
  assert.match(ui.byId('sovitsPrepareAvailability').textContent,/本机易辰桌面设置/);
  await nativeFiles();await ui.byId('sovitsPrepareStart').onclick();
  assert.deepEqual(ui.hostCalls,[]);assert.equal(prepareCalls().filter(([,body])=>body).length,0);

  ui=setup([sovits(),external],{schema_version:1,available:false,modes:[],missing:['sovits-environment'],code:'runtime_environment_missing'});
  ui.setHealth({status:'runtime_missing',last_error:'SOVITS-INFERENCE'});await ui.load();
  assert.match(ui.byId('sovitsRuntimeState').textContent,/依赖检查未通过/);
  assert.match(ui.byId('sovitsDependencyIssue').textContent,/独立运行环境.*设置的“依赖”页补全.*重启/);
  assert.match(ui.byId('sovitsAvailability').textContent,/两权重已安装/);
  assert.match(ui.byId('sovitsReferenceState').textContent,/使用声库自带参考/);
  ui=setup([sovits(true),external]);ui.setHealth({status:'reference_missing',last_error:'SOVITS-MODEL-MISSING'});await ui.load();
  assert.match(ui.byId('sovitsRuntimeState').textContent,/依赖检查通过/);
  assert.match(ui.byId('sovitsAvailability').textContent,/两权重已安装/);
  assert.match(ui.byId('sovitsReferenceState').textContent,/音频未选择.*文本未填写/);
  const missing=sovits();missing.local_voice_catalog=[];
  ui=setup([missing,external]);ui.setHealth({status:'model_missing',last_error:'SOVITS-INFERENCE'});await ui.load();
  assert.match(ui.byId('sovitsAvailability').textContent,/双权重未安装/);
  assert.equal(ui.byId('sovitsReferenceOverride').open,false);
  ui.errors.runtimeMissing=true;
  ui.byId('sovitsPreparePanel').open=true;await ui.byId('sovitsPreparePanel').ontoggle();
  await nativeFiles();
  const gptInput=ui.byId('sovitsGptFile'),weightInput=ui.byId('sovitsWeightFile');
  const referenceInput=ui.byId('sovitsImportReferenceFile');
  await referenceInput.onclick();
  ui.byId('sovitsImportReferenceText').value='Pending reference transcript';
  ui.byId('sovits-speed').value='1.25';
  assert.match(ui.byId('sovitsPendingFilesState').textContent,/2\/2.*尚未导入/);
  const assertDraft=()=>{
    assert.equal(ui.byId('sovitsGptFile'),gptInput);
    assert.equal(ui.byId('sovitsWeightFile'),weightInput);
    assert.equal(ui.byId('sovitsImportReferenceFile'),referenceInput);
    assert.equal(ui.byId('sovitsGptFileName').textContent,'GPT.ckpt');
    assert.equal(ui.byId('sovitsWeightFileName').textContent,'SoVITS.pth');
    assert.equal(ui.byId('sovitsImportReferenceFileName').textContent,'pending-reference.wav');
    assert.equal(ui.byId('sovitsImportReferenceText').value,'Pending reference transcript');
    assert.equal(ui.byId('sovits-speed').value,'1.25');
    assert.equal(ui.byId('sovitsPreparePanel').open,true);
    assert.equal(ui.byId('sovitsPrepareStart').disabled,true);
    assert.match(ui.byId('sovitsPrepareAvailability').textContent,/推理环境未安装/);
    assert.match(ui.byId('sovitsPendingFilesState').textContent,/尚未导入/);
    assert.equal(ui.reads,0);
    assert.equal(prepareCalls().filter(([,body])=>body).length,0);
  };
  await ui.byId('sovitsRefresh').onclick();assertDraft();
  await ui.byId('sovitsSave').onclick();assertDraft();
  assert.equal(ui.writes.length,1);
  assert.equal(ui.writes[0].options.speed,1.25);
  assert.match(ui.byId('sovitsState').textContent,/参数已保存并回读确认/);
  assert.match(ui.byId('sovitsAvailability').textContent,/双权重未安装/);
  ui.externalUnchanged();

  const cpuOnly=checkedDeps(['cpu_fp32']);
  const gpuSaved=sovits();gpuSaved.options.mode='gpu_fp16';
  ui=setup([gpuSaved,external],cpuOnly);await ui.load();
  assert.equal(ui.byId('sovitsMode').value,'gpu_fp16','saved GPU selection must not silently become CPU');
  assert.match(ui.byId('sovitsMode').innerHTML,/value="gpu_fp16" selected disabled/);
  assert.match(ui.byId('sovitsModeNote').textContent,/所选.*不可用/);
  assert.equal(ui.byId('sovitsSave').disabled,true);
  await ui.byId('sovitsSave').onclick();
  assert.equal(ui.writes.length,0);assert.match(ui.byId('sovitsState').textContent,/所选推理档位.*不可用/);
  assert.equal(ui.calls.filter(([url])=>url.startsWith('/api/llm/sovits/imports')).length,0,'mode availability must not eagerly fetch imports');
  assert.equal(ui.reads,0);ui.externalUnchanged();
  ui.byId('sovitsMode').value='cpu_fp32';ui.byId('sovitsMode').onchange();
  assert.equal(ui.byId('sovitsSave').disabled,false);
  assert.match(ui.byId('sovitsModeNote').textContent,/仅支持 CPU FP32/);
  await ui.byId('sovitsSave').onclick();
  assert.equal(ui.writes.length,1);assert.equal(ui.writes[0].options.mode,'cpu_fp32');

  ui=setup([gpuSaved,external],cpuOnly);await ui.load();
  const untouchedGptInput=ui.byId('sovitsGptFile');
  ui.setDependencyCheck(null);
  await ui.byId('sovitsRefresh').onclick();
  assert.equal(ui.byId('sovitsGptFile'),untouchedGptInput);
  assert.equal(ui.byId('sovitsMode').value,'gpu_fp16');
  assert.doesNotMatch(ui.byId('sovitsMode').innerHTML,/value="gpu_fp16"[^>]*disabled/);
  assert.equal(ui.byId('sovitsSave').disabled,true);
  assert.match(ui.byId('sovitsModeNote').textContent,/尚未核实/);

  const allModes=['cpu_fp32','gpu_fp32','gpu_fp16'];
  ui=setup([gpuSaved,external],checkedDeps(allModes));await ui.load();
  assert.equal(ui.byId('sovitsSave').disabled,false);
  assert.doesNotMatch(ui.byId('sovitsMode').innerHTML,/value="gpu_fp16"[^>]*disabled/);
  assert.match(ui.byId('sovitsModeNote').textContent,/CUDA 设备与实际合成尚未验证/);
  assert.doesNotMatch(ui.byId('sovitsRuntimeState').textContent,/实际推理已验证/);
  ui.externalUnchanged();

  const disabledGpu=sovits();disabledGpu.options.mode='gpu_fp16';
  ui=setup([disabledGpu,external],cpuOnly);ui.setHealth({status:'disabled'});await ui.load();
  assert.equal(ui.byId('sovitsMode').value,'gpu_fp16');
  assert.match(ui.byId('sovitsMode').innerHTML,/value="gpu_fp16" selected disabled/);
  assert.equal(ui.byId('sovitsSave').disabled,true);
  assert.match(ui.byId('sovitsModeNote').textContent,/所选.*不可用/);
  ui=setup([disabledGpu,external],null);ui.setHealth({status:'ready',runtime_binary_modes:allModes});await ui.load();
  assert.doesNotMatch(ui.byId('sovitsMode').innerHTML,/value="gpu_fp16"[^>]*disabled/);
  assert.match(ui.byId('sovitsModeNote').textContent,/尚未核实/);
  assert.equal(ui.byId('sovitsTestControls').disabled,true,'health metadata is not a saved dependency check');
})().catch(error=>{console.error(error);process.exitCode=1});
"""
    root = Path(native_frontend.__file__).with_name("native_ui")
    model_source = "\n".join((root / name).read_text(encoding="utf-8") for name in ("model-connection.js", "model-local-speech.js", "model-channel-editor.js", "model.js"))
    harness = tmp_path / "local-model-settings.cjs"
    harness.write_text("const MODEL_SOURCE=" + json.dumps(model_source) + ";\n" + source, encoding="utf-8")
    completed = subprocess.run(["node", str(harness)], capture_output=True, text=True,
                               encoding="utf-8", errors="replace")
    assert completed.returncode == 0, (completed.stdout or "") + (completed.stderr or "")
