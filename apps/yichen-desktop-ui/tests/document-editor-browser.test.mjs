import assert from 'node:assert/strict';
import { readFile, mkdir } from 'node:fs/promises';
import { createServer } from 'node:http';
import { resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import test from 'node:test';
import { build } from 'esbuild';

const root = fileURLToPath(new URL('../../..', import.meta.url));
const output = resolve(root, '.notebook-build/standard-surface-browser');

test('shared document surface and legacy host enforce permission and preserve projection state', {timeout:120000}, async () => {
  const automation = process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT;
  const { chromium } = await import(automation ? pathToFileURL(resolve(automation,'index.mjs')).href : 'playwright');
  await mkdir(output, {recursive:true});
  await build({absWorkingDir:root,entryPoints:['apps/yichen-desktop-ui/tests/browser/document-editor-harness.tsx'],bundle:true,format:'esm',platform:'browser',outfile:resolve(output,'harness.js'),loader:{'.css':'css'},plugins:[{name:'inline-css',setup(build){build.onResolve({filter:/\.css\?inline$/},args=>({path:resolve(args.resolveDir,args.path.slice(0,-7)),namespace:'inline-css'}));build.onLoad({filter:/.*/,namespace:'inline-css'},async args=>({contents:`export default ${JSON.stringify(await readFile(args.path,'utf8'))};`,loader:'js'}));}}]});
  const server = createServer(async (request,response) => {
    try {
      if(request.url === '/') {response.setHeader('content-type','text/html');response.end('<!doctype html><html><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="stylesheet" href="/harness.css"><style>body{margin:0;font:14px system-ui;background:#eef2f1}#document{padding:20px;overflow:auto;max-height:700px}#other-mount{max-height:700px;overflow:auto}#root>section{margin:12px;padding:12px;background:white}#canvas{height:420px;display:flex}#field{position:static}.object-field-editor{position:static!important}.standard-text-source{min-height:80px}#bound-source .standard-text-source{height:100px;max-height:100px}</style></head><body><div id="document"></div><div id="other-mount"></div><div id="root"></div><script type="module" src="/harness.js"></script></body></html>');return;}
      if(!['/harness.js','/harness.css'].includes(request.url||'')){response.writeHead(404).end();return;}
      response.setHeader('content-type',request.url.endsWith('.css')?'text/css':'text/javascript');
      response.end(await readFile(resolve(output,request.url.slice(1))));
    } catch(error){response.writeHead(500).end(String(error));}
  });
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  let browser;
  try {
    browser = await chromium.launch({headless:true,...(process.env.YICHEN_BROWSER_EXECUTABLE_PATH?{executablePath:process.env.YICHEN_BROWSER_EXECUTABLE_PATH}:{})});
    const address=server.address();assert.ok(address&&typeof address!=='string');
    const page=await browser.newPage({viewport:{width:1200,height:900}});
    const errors=[];page.on('pageerror',error=>errors.push(error.message));
    await page.goto(`http://127.0.0.1:${address.port}/`);
    await page.waitForFunction(()=>window.standardSurface?.plain.current&&window.standardSurface?.rich.current);
    const projection=await page.evaluate(()=>{
      const h=window.standardSurface,e=h.editor;
      e.format('selectAll');const before=JSON.stringify(e.read()),selection=e.selection().text,count=h.changes.length;
      e.setPresentation('read');const during=e.selection().text;e.setPresentation('quick');e.setPresentation('full');
      e.mount(document.querySelector('#other-mount'));
      return {same:before===JSON.stringify(e.read()),selection,during,after:e.selection().text,count,afterCount:h.changes.length,canvas:document.querySelector('#other-mount canvas')!==null};
    });
    assert.equal(projection.same,true);assert.ok(projection.selection.includes('alpha'));assert.equal(projection.during,projection.selection);assert.equal(projection.after,projection.selection);assert.equal(projection.count,projection.afterCount);assert.equal(projection.canvas,true);
    const readonly=await page.evaluate(()=>{
      const h=window.standardSurface,e=h.editor;e.setPresentation('read');const before=JSON.stringify(e.read());
      const operations=[()=>e.setContent(h.content),()=>e.configurePage(h.page),()=>e.format('bold'),()=>e.insert([{value:'no'}]),()=>e.replaceSelection([{value:'no'}]),()=>e.updateElement('opaque-image',{width:200}),()=>e.replaceMatch('no'),()=>e.appendPhysicalPages([h.content]),()=>e.captureAnnotationSelection(),()=>e.captureInsertionPoint()];
      const rejected=operations.map(operation=>{try{operation();return false;}catch{return true;}});
      e.setReadOnly(true);e.setReadingMode(false);let independent=false;try{e.insert([{value:'no'}]);}catch{independent=true;}
      return {rejected,independent,same:before===JSON.stringify(e.read())};
    });
    assert.ok(readonly.rejected.every(Boolean));assert.equal(readonly.independent,true);assert.equal(readonly.same,true);
    const legacy=await page.evaluate(()=>{
      const h=window.standardSurface,oldPlain=h.plain.current,oldRich=h.rich.current;
      h.setLegacy(true,'read');
      const check=handle=>[()=>handle.insertText('no'),()=>handle.replaceSelection('no'),()=>handle.replaceContent(handle.getContent()),()=>handle.replaceDocument(handle.getContent()),()=>handle.replaceDocumentFromHtml('<p>no</p>')].map(operation=>{try{operation();return false;}catch(error){return String(error).includes('read_only');}});
      const presentation=[...check(oldPlain),...check(oldRich)];
      h.setLegacy(false,'full');const permission=[...check(h.plain.current),...check(h.rich.current)];
      return {presentation,permission};
    });
    assert.ok(legacy.presentation.every(Boolean));assert.ok(legacy.permission.every(Boolean));
    await page.locator('[aria-label="Legacy source"]').focus();await page.keyboard.type('blocked');
    assert.equal(await page.locator('[aria-label="Legacy source"]').inputValue(),'source text');
    await page.locator('[aria-label="Legacy rich"]').click();await page.keyboard.type('blocked');
    assert.equal(await page.evaluate(()=>window.standardSurface.rich.current.getContent().text),'rich source');
    await page.evaluate(()=>window.standardSurface.setLegacy(true,'full'));
    const source=page.locator('[aria-label="Bound source"]');
    await source.fill('changed source');await source.press('Control+z');
    assert.equal(await source.inputValue(),'one\ntwo\nthree');await source.press('Control+y');
    assert.equal(await source.inputValue(),'changed source');
    await source.fill('line\n'.repeat(80));
    await source.evaluate(element=>{element.setSelectionRange(2,5,'backward');element.scrollTop=120;});
    await page.waitForFunction(()=>window.standardSurface.sourceBuffer.getScrollPosition().top===120);
    await page.evaluate(()=>window.standardSurface.remountWidget('source'));
    const restoredSource=await source.evaluate(element=>({text:element.value,start:element.selectionStart,end:element.selectionEnd,scrollTop:element.scrollTop}));
    assert.equal(restoredSource.text,'line\n'.repeat(80));assert.equal(restoredSource.start,2);assert.equal(restoredSource.end,5);assert.equal(restoredSource.scrollTop,120);
    await source.dispatchEvent('compositionstart',{data:'composing'});
    assert.equal(await page.evaluate(()=>window.standardSurface.sourceBuffer.isComposing()),true);
    await source.dispatchEvent('compositionend',{data:'composed'});
    await page.evaluate(()=>window.standardSurface.sourceBuffer.waitForComposition());
    await page.evaluate(()=>window.standardSurface.setLegacy(true,'read'));
    assert.equal(await page.evaluate(()=>{try{window.standardSurface.sourceBuffer.undo();return false;}catch{return true;}}),true);
    await page.evaluate(()=>window.standardSurface.setLegacy(true,'full'));
    const canvasText=page.locator('[aria-label="画布文字"]');
    await canvasText.click();await canvasText.evaluate(element=>element.setSelectionRange(1,6,'backward'));
    await page.locator('[aria-label="放大画布"]').click();
    await page.evaluate(async()=>{await window.standardSurface.canvasInteraction.waitForComposition();window.standardSurface.remountWidget('canvas');});
    assert.equal(await canvasText.evaluate(element=>element.selectionStart),1);assert.equal(await canvasText.evaluate(element=>element.selectionEnd),6);
    assert.equal(await page.locator('#canvas .canvas-toolbar output').textContent(),'95%');
    await canvasText.dispatchEvent('compositionstart',{data:'canvas'});
    assert.equal(await page.evaluate(()=>window.standardSurface.canvasInteraction.isComposing()),true);
    await canvasText.dispatchEvent('compositionend',{data:'canvas'});
    await page.evaluate(()=>window.standardSurface.canvasInteraction.waitForComposition());
    const quick=await page.evaluate(()=>{
      const e=window.standardSurface.editor;e.setReadOnly(false);e.setPresentation('quick');
      const before=JSON.stringify(e.read());
      const rejected=[()=>e.format('table',{rows:2,cols:2}),()=>e.configurePage(window.standardSurface.page),()=>e.insert([{type:'image',value:'invalid'}]),()=>e.appendPhysicalPages([window.standardSurface.content])].map(operation=>{try{operation();return false;}catch{return true;}});
      e.insert([{value:'quick text'}]);const typed=JSON.stringify(e.read());e.format('undo');const undone=JSON.stringify(e.read());e.format('redo');
      return {rejected,changed:typed!==before,undo:undone===before,redo:JSON.stringify(e.read())===typed};
    });
    assert.ok(quick.rejected.every(Boolean));assert.equal(quick.changed,true);assert.equal(quick.undo,true);assert.equal(quick.redo,true);
    await page.locator('[aria-label="语义块名称"]').fill('unsaved semantic');
    await page.evaluate(()=>window.standardSurface.remountWidget('semantic'));
    assert.equal(await page.locator('[aria-label="语义块名称"]').inputValue(),'unsaved semantic');
    await page.locator('[aria-label="手写画布高度"]').fill('420');
    await page.evaluate(()=>window.standardSurface.remountWidget('ink'));
    assert.equal(await page.locator('[aria-label="手写画布高度"]').inputValue(),'420');
    await page.locator('[aria-label="对象输入框内容"]').fill('unsaved field');
    await page.evaluate(()=>window.standardSurface.remountWidget('field'));
    assert.equal(await page.locator('[aria-label="对象输入框内容"]').inputValue(),'unsaved field');
    const canvas=page.locator('#other-mount canvas').first();
    const pixels=await canvas.evaluate(element=>{const context=element.getContext('2d'),data=context.getImageData(0,0,element.width,element.height).data;let ink=0;for(let i=0;i<data.length;i+=4)if(data[i+3]>0&&(data[i]<220||data[i+1]<220||data[i+2]<220))ink++;return ink;});
    assert.ok(pixels>100,'the actual engine must render visible document pixels');
    await page.screenshot({path:resolve(output,'desktop.png'),fullPage:true});
    await page.setViewportSize({width:390,height:844});
    await page.screenshot({path:resolve(output,'mobile.png'),fullPage:true});
    assert.deepEqual(errors,[]);
  } finally {await browser?.close();await new Promise(resolve=>server.close(resolve));}
});
