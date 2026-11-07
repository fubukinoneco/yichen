import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import test from 'node:test';
import {fileURLToPath} from 'node:url';
import {JSDOM,VirtualConsole} from 'jsdom';
import {buildRenderDocument} from '../../core/beichen_hub/data_chart_toolkit/assets/webview-document.mjs';
import {css,header,table,specFor,basisNotes} from '../../core/beichen_hub/data_chart_toolkit/assets/toolkit-layout.mjs';
import {TYPES} from '../../core/beichen_hub/data_chart_toolkit/assets/toolkit-validation.mjs';

const root=fileURLToPath(new URL('../../',import.meta.url));
const fixtures=path.join(root,'tests/beichen_hub/fixtures/data_chart');
const assets=path.join(root,'core/beichen_hub/data_chart_toolkit/assets');
const cache=new Map();
const readText=file=>{if(!cache.has(file))cache.set(file,fs.readFileSync(file,'utf8'));return cache.get(file);};
const fixture=type=>JSON.parse(readText(path.join(fixtures,type+'.json')));
const pageSource=readText(path.join(assets,'webview-page.js'));
const nativeHtml=(extra='')=>`<!doctype html><html><head><style>.native-safe{fill:#087e8b} .external{fill:url(https://private.invalid/leak)}</style></head><body><div class="diagram-container"><svg viewBox="0 0 800 400" xmlns="http://www.w3.org/2000/svg"><defs><marker id="arrow"><path d="M0 0 L4 2 L0 4"/></marker></defs><rect width="300" height="120" class="native-safe"/><text x="12" y="30">Fixed diagram</text>${extra}</svg></div></body></html>`;
const payload=html=>{
  const dom=new JSDOM(html,{runScripts:'outside-only'});
  try{return JSON.parse(dom.window.document.getElementById('yichen-chart-document').textContent);}finally{dom.window.close();}
};

test('all fourteen fixture documents share the original layout and only fixed inline sources',()=>{
  for(const type of TYPES){
    const input=fixture(type),reads=[];
    const options={readText:file=>{reads.push(path.relative(assets,file));return readText(file);},...(TYPES.slice(0,10).includes(type)?{nativeHtml:nativeHtml()}: {})};
    const {html}=buildRenderDocument(input,options);
    const dom=new JSDOM(html,{runScripts:'outside-only'});
    try{
      const document=dom.window.document,data=JSON.parse(document.getElementById('yichen-chart-document').textContent);
      assert.equal(data.header,header(input));assert.equal(data.type,type);
      assert(html.includes(css));assert.equal(document.querySelectorAll('script[src],link[rel="stylesheet"]').length,0);
      const policy=document.querySelector('meta[http-equiv="Content-Security-Policy"]').content;
      const nonce=policy.match(/'nonce-([^']+)'/)[1];
      assert.match(policy,/connect-src 'none'/);assert.match(policy,/script-src-attr 'none'/);assert.match(policy,/font-src data:/);assert(!policy.includes("script-src 'unsafe-inline'"));
      for(const source of document.querySelectorAll('script')){
        assert.equal(source.getAttribute('nonce'),nonce);
        if(source.type!=='application/json')new vm.Script(source.textContent,{filename:'fixed-chart-source.js'});
      }
      assert(reads.includes('webview-page.js'));
      if(type==='mindmap'){
        assert.equal(data.mode,'mindmap');assert.equal(data.notes,basisNotes(input.data));assert(reads.some(file=>file.endsWith('template.html')));
      }else if(['line','bar','pie'].includes(type)){
        assert.equal(data.mode,'statistical');assert.equal(data.table,table(type,input.data));assert.deepEqual(data.spec,specFor(type,input.data));
        assert.deepEqual(reads.filter(file=>file.endsWith('.min.js')).map(file=>path.basename(file)),['vega.min.js','vega-lite.min.js','vega-embed.min.js']);
        if(type==='line')assert.equal(data.expectedLineSegments,2);
      }else{assert.equal(data.mode,'native');assert.equal(reads.length,1);}
    }finally{dom.window.close();}
  }
});

test('author strings cannot terminate JSON, create tags or add executable sources',()=>{
  const attack='</script><img src="https://private.invalid/leak" onerror="window.authorRan=true"><script>window.authorRan=true</script>';
  for(const type of ['class','mindmap','bar']){
    const input=fixture(type);input.title=attack;input.id=attack;input.prototype=attack;input.purpose=attack;input.limits=attack;
    if(type==='mindmap'){input.data.label=attack;input.data.intro=attack;input.data.basis.logic=attack;}
    if(type==='bar'){input.data.source=attack;input.data.unit=attack;input.data.xLabel=attack;input.data.yLabel=attack;input.data.values[0].x=attack;}
    const {html}=buildRenderDocument(input,{readText,...(type==='class'?{nativeHtml:nativeHtml('<script>window.authorRan=true</script>')}: {})});
    const dom=new JSDOM(html,{runScripts:'outside-only'});
    try{
      const document=dom.window.document,data=JSON.parse(document.getElementById('yichen-chart-document').textContent),probe=document.createElement('article');
      probe.innerHTML=data.header+(data.table??'')+(data.notes??'');
      assert.equal(probe.querySelectorAll('script,img,iframe').length,0);assert(probe.textContent.includes(attack));assert.equal(document.querySelectorAll('img,script[src]').length,0);
      for(const source of document.querySelectorAll('script:not([type="application/json"])'))new vm.Script(source.textContent);
    }finally{dom.window.close();}
  }
  const invalid=fixture('bar');invalid.data.values[0].y=attack;
  assert.throws(()=>buildRenderDocument(invalid,{readText}),error=>error.code==='input/number');
});

async function pageHarness(input,{html=nativeHtml(),height=900,linePath='M0 0 L10 10 M20 20 L30 30',early=false}={}){
  const built=buildRenderDocument(input,{readText,...(TYPES.slice(0,10).includes(input.type)?{nativeHtml:html}: {})});
  const dom=new JSDOM(built.html,{runScripts:'outside-only',pretendToBeVisual:true,virtualConsole:new VirtualConsole()});
  const {window}=dom,messages=[],waiters=[];
  const state={height};
  window.ipc={postMessage:value=>{messages.push(JSON.parse(value));while(waiters.length)waiters.shift()();}};
  Object.defineProperty(window.document,'fonts',{value:{ready:Promise.resolve()}});
  Object.defineProperty(window.HTMLElement.prototype,'getBoundingClientRect',{value:function(){
    if(this.id==='static-artifact')return {x:0,y:0,left:0,top:0,width:parseFloat(this.style.width)||1280,height:state.height,right:1280,bottom:state.height};
    if(this.id==='chart-content')return {x:40,y:300,left:40,top:300,width:(parseFloat(window.document.getElementById('static-artifact')?.style.width)||1280)-80,height:400,right:1240,bottom:700};
    return {x:40,y:300,left:40,top:300,width:216,height:80,right:256,bottom:380};
  }});
  Object.defineProperty(window.HTMLElement.prototype,'scrollWidth',{get(){return this.id==='static-artifact'?parseFloat(this.style.width)||1280:1000;}});
  Object.defineProperty(window.HTMLElement.prototype,'scrollHeight',{get(){return 400;}});
  Object.defineProperty(window.HTMLElement.prototype,'offsetParent',{get(){return this.parentElement;}});
  window.CSSStyleSheet.prototype.replaceSync=function(source){
    const style=window.document.createElement('style');style.textContent=source;window.document.head.append(style);this.cssRules=style.sheet.cssRules;style.remove();
  };
  if(['line','bar','pie'].includes(input.type))window.vegaEmbed=async()=>{
    const plot=window.document.getElementById('plot');plot.innerHTML=`<svg><text>fixed</text><g class="mark-line"><path d="${linePath}"/></g></svg>`;return {view:{}};
  };
  const wait=async count=>{
    while(messages.length<count)await Promise.race([new Promise(resolve=>waiters.push(resolve)),new Promise((_,reject)=>setTimeout(()=>reject(Error('No fixed page receipt')),2000))]);
    return messages[count-1];
  };
  window.eval(pageSource);
  if(early)await window.__YICHEN_CHART_VIEWPORT_APPLIED__();
  if(input.type==='mindmap'){
    const source=Array.from(window.document.querySelectorAll('script')).find(item=>item.textContent.includes('const DATA = '));window.eval(source.textContent);
  }
  window.document.dispatchEvent(new window.Event('DOMContentLoaded'));
  return {dom,window,messages,state,wait};
}

test('native DOM projection removes active content and external URLs but keeps safe SVG and styles',async()=>{
  const attack='<script>window.authorRan=true</script><foreignObject><img src="https://private.invalid/leak"/></foreignObject><a href="javascript:window.authorRan=true"><text x="2" y="2">linked text</text></a><use href="https://private.invalid/leak"/><path onclick="window.authorRan=true" style="fill:url(https://private.invalid/leak);stroke:#087e8b" marker-end="url(#arrow)" d="M1 1 L2 2"/>';
  const fontStyle='/* Fixed embedded font notice. */ @font-face{font-family:FixedMono;src:url(data:font/woff2;base64,AA==)}';
  const harness=await pageHarness(fixture('class'),{html:nativeHtml(attack).replace('</head>',`<style>${fontStyle}</style></head>`)});
  try{
    const layout=await harness.wait(1);assert.equal(layout.phase,'layout');assert.equal(layout.width,1280);assert.equal(layout.height,900);
    const document=harness.window.document,svg=document.querySelector('#chart-content > svg');
    assert(svg);assert.equal(svg.querySelectorAll('script,foreignObject,image,img,a,[onclick],[src]').length,0);assert.equal(svg.querySelector('use').getAttribute('href'),null);
    assert.equal(svg.querySelector('path[marker-end]').getAttribute('marker-end'),'url(#arrow)');assert.equal(svg.querySelector('path[marker-end]').style.fill,'');assert.equal(svg.querySelector('path[marker-end]').style.stroke,'#087e8b');
    assert(Array.from(document.querySelectorAll('style')).some(style=>style.textContent.includes('.native-safe')));
    assert(Array.from(document.querySelectorAll('style')).some(style=>style.textContent.includes('Fixed embedded font notice.')&&style.textContent.includes('data:font/woff2;base64,AA==')));
    assert(!Array.from(document.querySelectorAll('style')).some(style=>style.textContent.includes('private.invalid')));assert.equal(harness.window.authorRan,undefined);
    await harness.window.__YICHEN_CHART_VIEWPORT_APPLIED__();const ready=await harness.wait(2);
    assert.equal(ready.phase,'ready');assert.deepEqual(ready.browserErrors,[]);assert.deepEqual(ready.externalRequests,[]);assert.equal(ready.audit.browserDocuments,1);
    assert(!JSON.stringify(harness.messages).includes('private.invalid'));
    await harness.window.__YICHEN_CHART_VIEWPORT_APPLIED__();assert.deepEqual(await harness.wait(3),{phase:'error',code:'render/geometry'});
  }finally{harness.dom.window.close();}
});

test('the viewport acknowledgement is one-shot and refuses a second layout size',async()=>{
  const early=await pageHarness(fixture('class'),{early:true});
  try{assert.deepEqual(await early.wait(1),{phase:'error',code:'render/geometry'});}finally{early.dom.window.close();}
  const resized=await pageHarness(fixture('class'));
  try{
    assert.equal((await resized.wait(1)).phase,'layout');resized.state.height=901;
    await resized.window.__YICHEN_CHART_VIEWPORT_APPLIED__();assert.deepEqual(await resized.wait(2),{phase:'error',code:'render/geometry'});assert(!resized.messages.some(message=>message.phase==='ready'));
  }finally{resized.dom.window.close();}
});

test('geometry and missing-data line paths fail with fixed codes and no author text',async()=>{
  const invalid=await pageHarness(fixture('class'),{html:nativeHtml('<path d="MNaN 1 L2 Infinity"/>')});
  try{assert.deepEqual(await invalid.wait(1),{phase:'error',code:'render/geometry'});}finally{invalid.dom.window.close();}
  const line=await pageHarness(fixture('line'),{linePath:'M0 0 L10 10 L20 20'});
  try{assert.deepEqual(await line.wait(1),{phase:'error',code:'chart/line-gap'});}finally{line.dom.window.close();}
});

test('the unchanged fixed mindmap template becomes the same static tree',async()=>{
  const input=fixture('mindmap'),harness=await pageHarness(input);
  try{
    const layout=await harness.wait(1);assert.equal(layout.phase,'layout');assert(layout.geometry.mindmapCards>0);
    assert.equal(harness.window.document.querySelectorAll('#static-artifact #tree').length,1);assert.equal(harness.window.document.querySelectorAll('#styleDock,#canvas,#panel').length,0);
    await harness.window.__YICHEN_CHART_VIEWPORT_APPLIED__();assert.equal((await harness.wait(2)).audit.templateInvocations,1);
  }finally{harness.dom.window.close();}
});

test('external API attempts emit only a fixed error receipt',async()=>{
  const harness=await pageHarness(fixture('class'));
  try{
    await harness.wait(1);assert.throws(()=>harness.window.fetch('https://private.invalid/leak'));
    assert.deepEqual(await harness.wait(2),{phase:'error',code:'render/browser'});assert(!JSON.stringify(harness.messages).includes('private.invalid'));
  }finally{harness.dom.window.close();}
});
