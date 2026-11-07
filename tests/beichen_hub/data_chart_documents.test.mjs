import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import {spawnSync} from 'node:child_process';
import test from 'node:test';
import {JSDOM} from 'jsdom';
import {documentModel,validateDocument,pageHeightLimit} from '../../core/beichen_hub/data_chart_toolkit/assets/document-contract.mjs';
import {validateEnvelope,TYPES} from '../../core/beichen_hub/data_chart_toolkit/assets/toolkit-validation.mjs';
import {buildRenderDocument} from '../../core/beichen_hub/data_chart_toolkit/assets/webview-document.mjs';
import {decodeRendererReceipt} from '../../core/beichen_hub/data_chart_toolkit/assets/toolkit-render.mjs';

const root=path.resolve(import.meta.dirname,'../..');
const readText=file=>fs.readFileSync(file,'utf8');
const reading=(text='Original text.\nSecond line. 😀')=>({id:'reading_sample',type:'reading',data:{source:{paragraphs:[{id:'p1',text}]}}});
const custom=()=>({id:'custom_sample',type:'text_custom',data:{source:{paragraphs:[{id:'title',text:'Original heading'},{id:'body',text:'Original body. No generated title or rewritten text.'}]},layout:{width:1280,height:500,font_size:24,blocks:[{id:'title_block',order:1,role:'heading',ref:{paragraph_id:'title'},x:40,y:40,width:1200,height:80},{id:'body_block',order:2,role:'body',ref:{paragraph_id:'body'},x:40,y:150,width:1200,height:150}]}}});
const table=()=>({id:'table_sample',type:'table',data:{columns:[{id:'key',label:'Key',key:true},{id:'value',label:'Value',unit:'kg'}],rows:[{id:'r1',cells:['A','1.20']},{id:'r2',cells:['B',null]},{id:'r3',cells:['C',-2.5]}]}});

test('legacy fourteen contracts remain valid; documents are independent minimal registrations',async()=>{
  for(const kind of TYPES){const input=JSON.parse(fs.readFileSync(path.join(root,'tests/beichen_hub/fixtures/data_chart',kind+'.json')));assert.equal((await validateEnvelope(input)).ok,true);}
  for(const input of [custom(),reading(),table()])assert.equal((await validateEnvelope(input)).engine,'fixed-document');
  const extra=reading();extra.prototype='unrelated';assert.throws(()=>validateDocument(extra),error=>error.code==='document/invalid');
});

test('reference completeness, duplication, order, bounds and layout problems are reported together without source text',()=>{
  const input=custom();input.data.layout.blocks[0].ref={paragraph_id:'body',start:0,end:10};input.data.layout.blocks[1].ref={paragraph_id:'body',start:0,end:999};input.data.layout.blocks[1].x=1200;input.data.layout.blocks[1].order=7;
  assert.throws(()=>documentModel(input),error=>{
    const codes=new Set(error.details.diagnostics.map(item=>item.code));for(const code of ['document/range','document/omission','document/block-bounds','document/order'])assert(codes.has(code));
    assert.equal(error.details.text_preserved,true);assert(!JSON.stringify(error.details).includes('Original'));return true;
  });
  const duplicate=reading('abc😀');duplicate.data.layout={refs:[{paragraph_id:'p1'},{paragraph_id:'p1'}]};
  assert.throws(()=>documentModel(duplicate),error=>error.details.diagnostics.some(item=>item.code==='document/duplicate')&&error.details.diagnostics.some(item=>item.code==='document/order'));
  const unicode=reading('A😀B');unicode.data.layout={refs:[{paragraph_id:'p1',start:0,end:2},{paragraph_id:'p1',start:2,end:3}]};
  assert.deepEqual(documentModel(unicode).blocks.map(block=>block.text),['A😀','B']);
  const overlap=custom();overlap.data.layout.blocks[1].y=60;assert.throws(()=>documentModel(overlap),error=>error.details.diagnostics.some(item=>item.code==='document/overlap'));
});

test('reading axes are fixed by original paragraphs or explicit media positions',()=>{
  const input=reading('first');input.data.source.paragraphs.push({id:'p2',text:'second'});
  assert.deepEqual(documentModel(input).blocks.map(block=>block.position),['1','2']);
  input.data.source.position_axis='media';assert.throws(()=>documentModel(input),error=>error.details.diagnostics.filter(item=>item.path.endsWith('/position')).length===2);
  input.data.source.paragraphs.forEach((paragraph,index)=>paragraph.position=['00:01.200','00:02.800'][index]);
  assert.deepEqual(documentModel(input).blocks.map(block=>block.position),['00:01.200','00:02.800']);
});

test('table values, units, null identity and three-rule styling are retained without aggregation',()=>{
  const input=table(),model=documentModel(input);assert.deepEqual(model.rows,input.data.rows);assert.equal(model.columns[1].unit,'kg');
  const {html}=buildRenderDocument(input,{readText});assert(html.includes('border-top:2px'));assert(html.includes('thead{border-bottom:1px'));assert(html.includes('border-bottom:2px'));assert(html.includes('th,.source-table td{border:0'));
  input.data.rows[0].cells.pop();assert.throws(()=>documentModel(input),error=>error.details.diagnostics.some(item=>item.code==='document/cell-count'));
});

test('document author data remains inert JSON and cannot provide HTML, images or chart compositions',()=>{
  const attack='</script><img src="https://private.invalid/leak"><script>window.authorRan=true</script>',input=reading(attack);
  const dom=new JSDOM(buildRenderDocument(input,{readText}).html,{runScripts:'outside-only'});
  try{const document=dom.window.document,payload=JSON.parse(document.getElementById('yichen-chart-document').textContent);assert.equal(payload.document.blocks[0].text,attack);assert.equal(document.querySelectorAll('img,script[src],iframe,svg').length,0);assert.equal(payload.header,undefined);assert.equal(document.querySelectorAll('script:not([type="application/json"])').length,1);}finally{dom.window.close();}
  input.data.html=attack;assert.throws(()=>documentModel(input),error=>error.code==='document/invalid');
});

test('dedicated document receipts do not relax legacy SVG checks or fixed raster limits',()=>{
  const model=documentModel(reading('abc')),value={schema_version:1,ok:true,geometry:{width:1280,height:600,plot:{x:40,y:40,width:1200,height:520},svgCount:0,svgTexts:0,svgShapes:0,mindmapCards:0,linePathMoveCommands:0,invalidCoordinates:false,overflow:false,document:{kind:'reading',pageIndex:1,pageCount:1,sourceUnits:1,visibleUnits:1,textNodes:1,sourceCharacters:3,visibleCharacters:3,minimumFontSize:24,contentComplete:true,contentExact:true,tableColumns:0,tableRows:0,headerCount:0,positionMarkers:1}},pixels:{width:2560,height:1200,bytes:32,non_white_pixels:1000,color_buckets:4},runtime:{version:'157.0.4341.24',distribution_mode:'bundled_preview',scale_factor:2},audit:{browserDocuments:1,browserExternalRequests:0,templateInvocations:0,vegaCompileInvocations:0,browserLibraryScripts:0}};
  const result=()=>({status:0,stdout:JSON.stringify(value)}),options={document:model,pageIndex:1};
  assert.equal(decodeRendererReceipt(result(),Buffer.alloc(32),options).geometry.document.kind,'reading');
  assert.throws(()=>decodeRendererReceipt(result(),Buffer.alloc(32)),error=>error.code==='render/geometry');
  value.geometry.document.contentComplete=false;assert.throws(()=>decodeRendererReceipt(result(),Buffer.alloc(32),options));value.geometry.document.contentComplete=true;
  value.runtime.scale_factor=1.5;assert.throws(()=>decodeRendererReceipt(result(),Buffer.alloc(32),options));
  assert.equal(pageHeightLimit(1280),8192);assert.equal(pageHeightLimit(3200),5242);
});

test('sequence selects one manuscript, reveals no legacy note fields, and returns two grouped artifacts',async()=>{
  const work=fs.mkdtempSync(path.join(os.tmpdir(),'chart-document-sequence-'));process.env.CHART_TOOLKIT_DATA_ROOT=work;
  try{
    const {dispatch}=await import('../../core/beichen_hub/sequence_protocol/data_chart_design/ability.mjs');
    await dispatch({action:'navigate',session:'document',trigger:'explicit_visual_request',trigger_evidence:'Existing text requested as image.',need:'Read the original.',expected_gain:'Readable reference.'});
    const selected=await dispatch({action:'select',session:'document',selection:[{id:'reading_sample',branch:'reading.general.v2'}]});
    assert(!('note_id' in selected.registration));assert.deepEqual(selected.forms.map(form=>form.type),['reading']);
    let calls=0;const input=reading();delete input.type;
    const result=await dispatch({action:'submit',session:'document',registrations:[input]},{renderImpl:async value=>{calls++;assert.deepEqual(Object.keys(value).sort(),['data','id','type']);return {png:'outputs/document/reading_sample.png',images:[{id:'reading_sample',png:'outputs/document/reading_sample.png',page:1,page_count:2,document_id:'reading_sample'},{id:'reading_sample-p2',png:'outputs/document/reading_sample-p2.png',page:2,page_count:2,document_id:'reading_sample'}]};}});
    assert.equal(result.images.length,2);assert.equal(calls,1);assert(result.images.every(item=>item.document_id==='reading_sample'));
    assert.equal((await dispatch({action:'submit',session:'document',registrations:[input]})).cached,true);
  }finally{fs.rmSync(work,{recursive:true,force:true});}
});

const nativeRoot=process.env.YICHEN_CHART_DOCUMENT_NATIVE_ROOT,nativeBinary=process.env.YICHEN_CHART_DOCUMENT_NATIVE_BINARY;
test('current fixed native renderer: three document kinds, pagination, overflow and preserved oversized source',{skip:!nativeRoot||!nativeBinary,timeout:300000},()=>{
  const evidence=fs.mkdtempSync(path.join(process.env.YICHEN_CHART_DOCUMENT_EVIDENCE_ROOT??path.join(root,'.validation'),'chart-document-native-'));
  function capture(name,input,pageIndex=1){
    const workspace=path.join(evidence,name);fs.mkdirSync(workspace);const documentPath=path.join(workspace,'document.html'),outputPath=path.join(workspace,'capture.png');
    fs.writeFileSync(documentPath,buildRenderDocument(input,{readText,pageIndex}).html,{flag:'wx'});
    const environment=Object.fromEntries(Object.entries(process.env).filter(([key])=>!key.toUpperCase().startsWith('WEBVIEW2_')));environment.WEBVIEW2_BROWSER_EXECUTABLE_FOLDER=path.join(nativeRoot,'runtime','webview2');
    const result=spawnSync(nativeBinary,[],{cwd:workspace,windowsHide:true,encoding:'utf8',timeout:60000,env:environment,input:JSON.stringify({schema_version:1,document_path:documentPath,output_path:outputPath,workspace_root:workspace,program_root:nativeRoot})});
    const response=JSON.parse(result.stdout);fs.writeFileSync(path.join(workspace,'native-receipt.json'),JSON.stringify(response,null,2));
    if(response.ok){const bytes=fs.readFileSync(outputPath);decodeRendererReceipt(result,bytes,{document:documentModel(input),pageIndex});assert(bytes.length<=32*1024*1024);return response;}
    return response;
  }
  for(const [name,input] of [['custom',custom()],['reading',reading()],['table',table()]]){const response=capture(name,input);assert.equal(response.ok,true,name+': '+JSON.stringify(response));}
  const long=reading();
  // Use smaller paragraphs so the complete original remains within source bounds.
  long.data.source.paragraphs=Array.from({length:45},(_,index)=>({id:'p'+index,text:'Original paragraph '+index+'. '+'Readable content. '.repeat(40)}));
  const before=JSON.stringify(long),first=capture('reading-two-p1',long,1);assert.equal(first.ok,true);assert.equal(first.geometry.document.pageCount,2);
  const second=capture('reading-two-p2',long,2);assert.equal(second.ok,true);assert.equal(second.geometry.document.pageCount,2);assert.equal(first.geometry.document.visibleCharacters+second.geometry.document.visibleCharacters,documentModel(long).characters);
  const oversized=reading('Readable original. '.repeat(10000)),original=JSON.stringify(oversized);assert.equal(capture('reading-too-large',oversized).error,'document/too-large');assert.equal(JSON.stringify(oversized),original);assert.equal(JSON.stringify(long),before);
  const overflow=custom();overflow.data.layout.blocks[0].height=10;overflow.data.layout.blocks[1].height=10;
  const rejected=capture('custom-overflow',overflow);assert.equal(rejected.error,'document/integrity');assert.equal(rejected.diagnostics.length,2);
  process.stdout.write('Native document evidence: '+evidence+'\n');
});
