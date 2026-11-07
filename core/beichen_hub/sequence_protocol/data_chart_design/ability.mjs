import fs from 'node:fs';
import path from 'node:path';
import assert from 'node:assert/strict';
import {createHash,randomUUID} from 'node:crypto';
import {confinedPath,renderChart} from '../../data_chart_toolkit/assets/toolkit.mjs';
import {DOCUMENT_TYPES,validateDocument} from '../../data_chart_toolkit/assets/document-contract.mjs';
const root=import.meta.dirname,io={reads:0,bytes:0};
const load=p=>{const s=fs.readFileSync(path.join(root,p),'utf8');io.reads++;io.bytes+=Buffer.byteLength(s);return JSON.parse(s);};
const entry=load('entry.json'),forms=new Map();
const digest=x=>createHash('sha256').update(JSON.stringify(x)).digest('hex');
const id=x=>assert(typeof x==='string'&&/^[a-z][a-z0-9_-]{0,63}$/.test(x)&&!/^(con|prn|aux|nul|com[1-9]|lpt[1-9])$/.test(x),'ID must be a portable lower-case identifier of 1..64 characters, without dots or reserved device names');
const text=(x,k,max=8000)=>assert(typeof x==='string'&&x.trim()&&x.length<=max,k+' requires nonempty text of at most '+max+' characters');
const formFor=e=>{if(!forms.has(e.id))forms.set(e.id,load(e.form));return forms.get(e.id);};
const render=renderChart;
const renderFailure=(error,id)=>{
 const code=typeof error?.code==='string'&&(/^(input|graph|chart|native|runtime|output|audit|safety)\/[a-z0-9_-]+$/.test(error.code)||/^render\/(timeout|size|geometry|browser|blank-pixels)$/.test(error.code)||/^document\/(invalid|too-large|integrity|bytes)$/.test(error.code))?error.code:'render_failed';
 const message=code==='input/text'?'Check title (1..180 characters) and prototype/purpose/limits (1..4000), plus the selected data text limits.':code==='native/schema'?'Use the selected form field names, required fields and exact enum values.':code.startsWith('graph/')?'Check IDs, references, required graph structure and the selected form.':code.startsWith('chart/')?'Check the selected statistical contract: values, ordering, missing values, unit and denominator.':code==='output/exists'?'Existing output is not overwritten; inspect its receipt before recovery.':'The fixed renderer rejected this figure; use its error code and the selected form to repair only unfinished figures.';
 const result={id,code,message};
 if(code.startsWith('document/')){
  result.text_preserved=true;result.message='Repair the reported source references or layout; original text is retained. At most two readable pages are allowed; oversized content remains text.';
  if(Array.isArray(error.details?.diagnostics))result.diagnostics=error.details.diagnostics.filter(item=>/^document\/[a-z-]+$/.test(item?.code)&&/^\/(?:data(?:\/(?:source|paragraphs|position_axis|position|text|id|layout|blocks|ref|refs|paragraph_id|start|end|role|order|x|y|width|height|columns|rows|cells|label|unit|key|font_size|line_height|paragraph_gap|alignment|accent|[0-9]{1,5}))*|id|type)?$/.test(item?.path)).slice(0,128).map(({code,path})=>({code,path}));
 }
 return result;
};

// One bounded session snapshot replaces duplicated registration files and form copies.
export async function dispatch(req,{renderImpl=render}={}){
 const {action,session}=req;id(session);const before={...io};
 assert(Buffer.byteLength(JSON.stringify(req))<=1024*1024,'request too large');
 fs.mkdirSync(confinedPath('sessions'),{recursive:true});
 const relative='sessions/'+session+'.json',file=confinedPath(relative);
 let state=null,result;
 if(fs.existsSync(file)){const text=fs.readFileSync(file,'utf8');io.reads++;io.bytes+=Buffer.byteLength(text);state=JSON.parse(text);}
 const save=()=>{
  const temporary=confinedPath(relative+'.'+randomUUID()+'.next');
  const fd=fs.openSync(temporary,'wx');
  try{fs.writeFileSync(fd,JSON.stringify(state));fs.fsyncSync(fd);}finally{fs.closeSync(fd);}
  confinedPath(relative);fs.renameSync(temporary,file);
 };
 if(action==='navigate'){
  assert(!state,'session exists; reuse its stage, do not restart');
  assert(['teaching','explicit_visual_request','persistent_confusion'].includes(req.trigger),'trigger not allowed');
  for(const k of ['need','trigger_evidence','expected_gain'])text(req[k],k);
  if(req.trigger==='persistent_confusion'){assert(Array.isArray(req.prior_explanation_refs)&&req.prior_explanation_refs.length&&req.prior_explanation_refs.length<=32,'prior_explanation_refs requires 1..32 references');for(const ref of req.prior_explanation_refs)text(ref,'prior_explanation_refs item');text(req.confusion_evidence,'confusion_evidence');}
  state={version:entry.version,session,stage:1,trigger:req.trigger,evidence:req.trigger_evidence,need:req.need,expected_gain:req.expected_gain};
  result={stage:1,name:entry.name,rules:entry.rules,columns:['branch','path','图','用途与适用','不用'],navigation:entry.navigation.map(e=>[e.id,e.path,e.name,e.use,e.avoid]),selection_contract:entry.selection,next:'无需图则exit；否则select。branch须取首列完整叶子ID（如bar.general.v2）；id自定无点实例名（如sales_bar）。单图只填id和branch；多图另填object、angle、purpose、single_insufficient和覆盖每对实例的pairwise。'};
 }else{
  assert(state&&state.version===entry.version,'missing or incompatible session');
  if(action==='exit'){
   assert([1,2].includes(state.stage),'cannot exit a submitted session');text(req.reason,'reason');state.stage='exited';result={stage:'exited',charts:0,reason:req.reason};
  }else if(action==='select'){
   assert.equal(state.stage,1);assert(Array.isArray(req.selection)&&req.selection.length&&req.selection.length<=14,'select 1..14 charts or exit');
   const ids=new Set(),selected=[],used=new Map();
   for(const x of req.selection){id(x.id);assert(!ids.has(x.id),'duplicate instance');ids.add(x.id);const e=entry.navigation.find(e=>e.id===x.branch);assert(e,'unknown branch');const f=formFor(e);used.set(e.id,f);selected.push({...x,type:e.type,semantic_keys:Object.keys(f.semanticFields)});}
   const documentSelection=selected.some(x=>DOCUMENT_TYPES.includes(x.type));
   if(documentSelection){assert.equal(selected.length,1,'a manuscript is one selected work; its pages are not complementary figures');assert(Object.keys(req.selection[0]).every(key=>['id','branch'].includes(key)),'document selection only needs id and branch');}
   if(selected.length>1){
    text(req.single_insufficient,'single_insufficient');assert(Array.isArray(req.pairwise)&&req.pairwise.length===selected.length*(selected.length-1)/2,'pairwise must cover every selected pair exactly once');
    for(const x of selected)for(const k of ['object','angle','purpose'])text(x[k],k,k==='purpose'?4000:8000);
    const pairs=new Set();
    for(const p of req.pairwise){assert(Array.isArray(p.ids)&&p.ids.length===2&&p.ids[0]!==p.ids[1]&&p.ids.every(x=>ids.has(x)),'pairwise.ids must name two different selected instance IDs');const key=[...p.ids].sort().join('\0');assert(!pairs.has(key),'duplicate pairwise comparison');pairs.add(key);text(p.distinction,'pairwise.distinction');}
    for(let i=0;i<selected.length;i++)for(let j=i+1;j<selected.length;j++){
     const a=selected[i],b=selected[j];assert(['object','angle','purpose'].some(k=>a[k].trim()!==b[k].trim()),'duplicate explanatory role');
     const p=req.pairwise.find(p=>p.ids?.length===2&&p.ids.includes(a.id)&&p.ids.includes(b.id));assert(p,'missing pair comparison');text(p.distinction,'pair distinction');
    }
   }
   state.stage=2;state.selection=selected;state.multi=selected.length>1?{single_insufficient:req.single_insufficient,pairwise:req.pairwise}:null;
   result={stage:2,selection:req.selection,registration:documentSelection?entry.document_registration:entry.registration,registration_limits:documentSelection?entry.document_limits:entry.registration_limits,forms:[...used.values()],next:documentSelection?'仅submit [{id,data}]。原文与布局分离，不补标题、不改写。优先一张、最多两张同稿PNG；仍超限明确失败并保留文本，不截文或缩小字号。':'submit登记后固定工具直接执行。branch/type及选择时已填的object/angle/purpose自动继承；省略即可，重填须逐字一致。title最多180字符，prototype/purpose/limits各最多4000，其余公共文本最多8000。返回简短图片回执，不回传整表，不另调render；正文仍由主模型解释。'};
  }else if(action==='submit'){
   assert([2,'failed','rendering','completed'].includes(state.stage),'select forms first');
   assert(Array.isArray(req.registrations)&&req.registrations.length===state.selection.length,'one registration per selected figure');
   const seen=new Set();
   const registrations=req.registrations.map(r=>{
    assert(!seen.has(r.id),'duplicate registration');seen.add(r.id);const s=state.selection.find(x=>x.id===r.id);assert(s,'unselected instance');
    for(const k of ['branch','type'])if(r[k]!==undefined)assert.equal(r[k],s[k],'identity mismatch');
    if(DOCUMENT_TYPES.includes(s.type)){
     assert(Object.keys(r).every(key=>['id','branch','type','data'].includes(key)),'document registration only accepts id/type/data; remove note and argumentation fields');
     return {id:r.id,type:s.type,data:r.data};
    }
    const v={...r,branch:s.branch,type:s.type};
    for(const k of ['object','angle','purpose']){if(s[k]){if(v[k]!==undefined)assert.equal(v[k],s[k],'selected role changed');v[k]=s[k];}}
    for(const k of ['title','note_id','audience','question','prototype','object','angle','purpose','source','limits'])text(v[k],k,k==='title'?180:['prototype','purpose','limits'].includes(k)?4000:8000);
    assert(Number.isInteger(v.note_version)&&v.note_version>0,'note_version positive integer');
    assert(v.data&&typeof v.data==='object'&&!Array.isArray(v.data),'data object required');
    if(!['mindmap','line','bar','pie'].includes(v.type)){
     const e=entry.navigation.find(e=>e.id===v.branch);
     v.data={schema_version:e.nativeSchemaVersion,diagram_type:v.type,...v.data,meta:{title:v.title,locale:'zh-CN',...v.data.meta}};
    }
    for(const k of s.semantic_keys)text(v.semantics?.[k],'semantics.'+k);
    return v;
   });
   const hash=digest(registrations);
   if(state.registration_hash&&state.registration_hash!==hash){
    assert.equal(state.stage,'failed','completed or uncertain submissions are immutable');
    for(const done of state.receipts)assert.equal(digest(registrations.find(r=>r.id===done.id)),digest(state.registrations.find(r=>r.id===done.id)),'cannot change a completed figure during partial repair');
   }
   if(state.stage==='completed')result={...state.result,cached:true};
   else if(state.stage==='rendering')throw Error('interrupted execution: inspect existing receipts before recovery; no blind replay');
   else{
    state.registrations=registrations;state.registration_hash=hash;state.receipts??=[];state.stage='rendering';save();
    for(const r of registrations){
     if(state.receipts.some(x=>x.id===r.id))continue;
     try{if(DOCUMENT_TYPES.includes(r.type))validateDocument(r);const receipt=await renderImpl(r,{outDir:'outputs/'+session});state.receipts.push({id:r.id,png:receipt.png,receipt:receipt.png.replace(/\.png$/,'.receipt.json'),...(receipt.images?{pages:receipt.images}:{})});save();}
     catch(e){state.stage='failed';state.failure=renderFailure(e,r.id);save();result={stage:3,status:'failed',completed:state.receipts.flatMap(item=>item.pages??[item]),error:state.failure,recovery:'可在同一会话修正失败项后再submit，只续未完成图；已成功项不得改动。不确定的既有输出先检查，不覆盖。'};break;}
    }
    if(!result){state.stage='completed';delete state.failure;state.result={stage:3,status:'completed',images:state.receipts.flatMap(item=>item.pages??[item])};result=state.result;}
   }
  }else throw Error('unknown action; use navigate/select/submit/exit');
 }
 save();
 fs.appendFileSync(confinedPath('disclosure.jsonl'),JSON.stringify({session,action,stage:state.stage,inputBytes:Buffer.byteLength(JSON.stringify(req)),responseBytes:Buffer.byteLength(JSON.stringify(result)),jsonReads:io.reads-before.reads,jsonReadBytes:io.bytes-before.bytes,registryStartupReadExcluded:true})+'\n');
 return result;
}
if(process.argv[1]&&path.resolve(process.argv[1])===path.resolve(import.meta.filename)){
 try{console.log(JSON.stringify(await dispatch(JSON.parse(fs.readFileSync(0,'utf8')))));}catch(e){console.error(JSON.stringify({ok:false,error:e.message}));process.exitCode=1;}
}
