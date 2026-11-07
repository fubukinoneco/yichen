import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';
import {decodeRendererReceipt,renderStatic} from '../../core/beichen_hub/data_chart_toolkit/assets/toolkit-render.mjs';

const receipt=()=>({schema_version:1,ok:true,
  geometry:{width:1280,height:1000,plot:{x:40,y:200,width:1200,height:700},svgCount:1,svgTexts:2,svgShapes:3,mindmapCards:0,linePathMoveCommands:0,invalidCoordinates:false,overflow:false},
  pixels:{width:1920,height:1500,bytes:32,non_white_pixels:10000,color_buckets:5},
  runtime:{version:'157.0.0.1 beta',distribution_mode:'system_registered',scale_factor:1.5},
  audit:{browserDocuments:1,browserExternalRequests:0,templateInvocations:0,vegaCompileInvocations:1,browserLibraryScripts:3}});
const result=value=>({status:0,stdout:JSON.stringify(value)});

test('native receipt preserves actual measurements and only fixed receipt fields',()=>{
  const value=receipt();value.geometry.private='secret';value.pixels.private='secret';value.runtime.private='secret';value.audit.private='secret';
  const decoded=decodeRendererReceipt(result(value),Buffer.alloc(32));
  assert.equal(decoded.runtime.version,'157.0.0.1 beta');assert.equal(decoded.pixels.non_white_pixels,10000);
  assert.equal(decoded.audit.browserDocuments,1);assert(!JSON.stringify(decoded).includes('secret'));
});

test('private preview receipts retain their distinct bundle mode and numeric SDK version',()=>{
  const value=receipt();
  value.runtime={version:'157.0.4341.24',distribution_mode:'bundled_preview',scale_factor:1.5};
  assert.deepEqual(decodeRendererReceipt(result(value),Buffer.alloc(32)).runtime,value.runtime);
});

test('helper nonzero, timeout, malformed streams and unsupported codes never become successful receipts',()=>{
  for(const value of [
    {status:1,stdout:JSON.stringify(receipt())},
    {status:0,stdout:'log\n'+JSON.stringify(receipt())},
    {status:0,stdout:'null'},
    {status:null,signal:'SIGTERM',stdout:JSON.stringify(receipt())},
    {status:null,error:{code:'ETIMEDOUT'},stdout:''},
  ])assert.throws(()=>decodeRendererReceipt(value,Buffer.alloc(32)),error=>error.code==='render/browser');
  assert.throws(()=>decodeRendererReceipt({status:1,stdout:'{"schema_version":1,"ok":false,"error":"render/blank-pixels"}'},Buffer.alloc(0)),error=>error.code==='render/blank-pixels');
});

test('fixed native exit diagnostics remain private without changing the top-level failure',()=>{
  for(const code of ['runtime/browser-exit-timeout','runtime/browser-exit-observer',
    'job_exit_timeout','job_status_failed','job_terminate_failed','render/denied']){
    const value={schema_version:1,ok:false,error:code,message:'private native body',
      path:'C:\\private\\profile',stderr:'private native log',details:{private:'body'}};
    assert.throws(()=>decodeRendererReceipt({status:1,stdout:JSON.stringify(value)},Buffer.alloc(0)),error=>{
      assert.equal(error.code,'render/browser');
      assert.equal(error.message,'The fixed native chart helper failed');
      assert.deepEqual(error.details,{native_error:code});
      assert(!JSON.stringify(error.details).includes('private'));
      return true;
    });
  }
});

test('unverified native values and malformed receipts never become private diagnostics',()=>{
  const base={schema_version:1,ok:false,error:'runtime/browser-exit-timeout'};
  const invalid=[
    {...base,error:'runtime/private-unknown'},
    {...base,error:'C:\\private\\profile'},
    {...base,error:'runtime/browser-exit-timeout\nprivate log'},
    {...base,error:{code:base.error,path:'private'}},
    {...base,error:[base.error]},
    {...base,error:null},
    {...base,error:17},
    {...base,schema_version:2},
    {...base,schema_version:'1'},
    {...base,schema_version:null},
    {...base,ok:true},
    {...base,ok:0},
    {...base,ok:'false'},
    {schema_version:1,error:base.error},
    null,
  ].map(value=>({status:1,stdout:JSON.stringify(value)}));
  for(const value of [...invalid,
    {status:1,stdout:'private log\n'+JSON.stringify(base)},
    {status:1,stdout:JSON.stringify(base)+'\nprivate log'},
    {status:null,signal:'SIGTERM',stdout:JSON.stringify(base)},
    {status:null,error:{code:'ETIMEDOUT'},stdout:JSON.stringify(base)},
  ])assert.throws(()=>decodeRendererReceipt(value,Buffer.alloc(0)),error=>{
    assert.equal(error.code,'render/browser');
    assert.deepEqual(error.details,{});
    assert(!JSON.stringify({message:error.message,details:error.details}).includes('private'));
    return true;
  });
  assert.throws(()=>decodeRendererReceipt({status:1,stdout:JSON.stringify({schema_version:1,ok:true,error:'render/timeout'})},Buffer.alloc(0)),error=>{
    assert.equal(error.code,'render/timeout');
    assert.equal(error.message,'The fixed native chart helper failed');
    assert.deepEqual(error.details,{});
    return true;
  });
});

test('invalid geometry, pixels, identity and audit fail closed',()=>{
  const corruptions=[
    value=>value.geometry.plot.width=99999,
    value=>value.geometry.invalidCoordinates=true,
    value=>value.geometry.svgShapes=0,
    value=>value.pixels.bytes=999,
    value=>value.pixels.width=1,
    value=>value.pixels.non_white_pixels=0,
    value=>value.pixels.color_buckets=1,
    value=>value.runtime.version='private path',
    value=>value.runtime.distribution_mode='chrome',
    value=>value.runtime.scale_factor=0,
    value=>value.audit.browserExternalRequests=1,
    value=>value.schema_version=2,
  ];
  for(const corrupt of corruptions){const value=receipt();corrupt(value);assert.throws(()=>decodeRendererReceipt(result(value),Buffer.alloc(32)),error=>error.code==='render/geometry');}
});

test('production adapter has no browser fallback and requires a fixed packaged helper',async()=>{
  const source=fs.readFileSync(new URL('../../core/beichen_hub/data_chart_toolkit/assets/toolkit-render.mjs',import.meta.url),'utf8');
  assert(!/playwright|chromium\.launch|CHART_TOOLKIT_CHROME/.test(source));
  assert.match(source,/buildRenderDocument\(input/);assert.match(source,/timeout:60000/);assert.match(source,/maxBuffer:64\*1024/);
  const before=process.env.CHART_TOOLKIT_RENDERER;
  try{delete process.env.CHART_TOOLKIT_RENDERER;await assert.rejects(renderStatic({},{}),error=>error.code==='runtime/renderer');}
  finally{if(before===undefined)delete process.env.CHART_TOOLKIT_RENDERER;else process.env.CHART_TOOLKIT_RENDERER=before;}
});
