#!/usr/bin/env node
import fs from 'node:fs';
import path from 'node:path';
import {spawnSync} from 'node:child_process';
import {createHash} from 'node:crypto';
import {pathToFileURL} from 'node:url';
import {ROOT,VENDOR,PIN,TYPES,SUPPORTED_TYPES,ToolkitError,validateEnvelope,normalizeEnvelope,prepareEnvelope} from './toolkit-validation.mjs';
import {renderStatic} from './toolkit-render.mjs';
import {ordinaryDriveSpelling} from './toolkit-paths.mjs';
import {DOCUMENT_TYPES,documentModel} from './document-contract.mjs';

export {validateEnvelope,normalizeEnvelope,TYPES,SUPPORTED_TYPES,ToolkitError};
if(!process.env.CHART_TOOLKIT_DATA_ROOT)throw new ToolkitError('runtime/data-root','The host must provide an owned chart data directory');
const root=fs.realpathSync.native(process.env.CHART_TOOLKIT_DATA_ROOT);
const within=(base,p)=>{const relative=path.relative(base,p);return relative===''||(!relative.startsWith('..'+path.sep)&&relative!=='..'&&!path.isAbsolute(relative));};
const sameSpelling=(a,b)=>path.relative(ordinaryDriveSpelling(a),ordinaryDriveSpelling(b))==='';
const cleanupCodes=new Set(['EACCES','EBUSY','EIO','ELOOP','ENOENT','ENOTDIR','ENOTEMPTY','EPERM',
  'input/missing-file','safety/path','safety/path-escape','safety/path-name','safety/path-link','safety/path-hardlink','safety/cleanup']);

function confinedPathUnder(base,name,{mustExist=false}={}) {
  if(typeof name!=='string'||!name)throw new ToolkitError('safety/path','Path must be nonempty text');
  const resolved=path.resolve(base,name);if(!within(base,resolved))throw new ToolkitError('safety/path-escape','Input and output paths must remain inside the current owned run directory');
  const relative=path.relative(base,resolved);
  for(const segment of relative.split(path.sep).filter(Boolean))if(/[<>:"|?*\x00-\x1f]/.test(segment)||/[. ]$/.test(segment)||/^(con|prn|aux|nul|com[1-9]|lpt[1-9])(?:\.|$)/i.test(segment))throw new ToolkitError('safety/path-name','Unsafe or nonportable path segment',{segment});
  let cursor=base;
  for(const segment of relative.split(path.sep).filter(Boolean)){
    cursor=path.join(cursor,segment);
    try{const stat=fs.lstatSync(cursor);if(stat.isSymbolicLink()||!within(base,fs.realpathSync.native(cursor)))throw new ToolkitError('safety/path-link','Symbolic links and junctions are not allowed in input/output paths',{path:name});
      if(stat.isFile()&&stat.nlink!==1)throw new ToolkitError('safety/path-hardlink','Hard-linked files are not allowed in input/output paths',{path:name});
    }catch(error){if(error.code!=='ENOENT')throw error;}
  }
  if(mustExist&&!fs.existsSync(resolved))throw new ToolkitError('input/missing-file','Input file does not exist',{path:name});
  return resolved;
}

export function confinedPath(name,options) { return confinedPathUnder(root,name,options); }

function renderScratchParent({create=false}={}) {
  const configured=process.env.CHART_TOOLKIT_RENDER_SCRATCH_ROOT;
  if(!configured){
    const parent=confinedPath('.toolkit-scratch');if(create)fs.mkdirSync(parent,{recursive:true});
    return confinedPath(parent,{mustExist:true});
  }
  // Keep Windows browser profiles and child cwd out of the long durable run path.
  const parent=path.join(path.dirname(root),'.toolkit-scratch');
  // Compare the configured spelling without resolving it through any links.
  if(!path.isAbsolute(configured)||!sameSpelling(parent,configured)||!fs.lstatSync(parent).isDirectory()||
      !sameSpelling(parent,fs.realpathSync.native(parent)))
    throw new ToolkitError('safety/path-escape','The renderer scratch directory is not the owned sibling of the chart run');
  return parent;
}

function reader(audit) {
  return file=>{audit.wrapperFsReadCalls++;const bytes=fs.readFileSync(file);audit.wrapperSuccessfulBytes+=bytes.length;return bytes.toString('utf8');};
}

function readEnvelope(file,readText) {
  file=confinedPath(file,{mustExist:true});
  const stat=fs.statSync(file);if(!stat.isFile()||stat.size>2*1024*1024)throw new ToolkitError('input/file-size','Input must be a regular JSON file no larger than 2 MiB');
  const content=readText(file);
  try{return {input:JSON.parse(content),sourceSha256:createHash('sha256').update(content).digest('hex'),sourceFile:path.relative(root,file)};}
  catch(error){throw new ToolkitError('input/json','Input is not valid JSON',{cause:error.message});}
}

function auditBase(){return {wrapperFsReadCalls:0,wrapperSuccessfulBytes:0,nativeFsReadCalls:0,nativeSuccessfulBytes:0,nativeProcesses:0,nativeCliInvocations:0,nativeOuterCliInvocations:0,nativeRendererInvocations:0,adapterNormalizationPasses:0,adapterNativeSchemaChecks:0,templateInvocations:0,vegaCompileInvocations:0,browserLibraryScripts:0,modelApiCalls:0,measurementScope:'Observed adapter-reader calls and metered native-process fs.readFileSync/readFile/promises.readFile calls, including module reads using those patched functions; excludes uninstrumented loader internals, browser, and OS reads.',processScope:'Adapter and metered native Node processes only; WebView2 helper and non-Node processes are not counted.'};}

function nativeRender(input,scratch,readText,audit) {
  const snapshot=path.join(scratch,'native.json'),html=path.join(scratch,'native.html'),meter=path.join(scratch,'native-io.jsonl');
  const candidate=structuredClone(input.data);candidate.meta.output='native.html';candidate.meta.animation='none';
  fs.writeFileSync(snapshot,JSON.stringify(candidate));
  const renderer=path.join(VENDOR,'renderers',input.type,`render-${input.type}.mjs`);
  const args=[renderer,snapshot,html];
  const quality=candidate.meta.quality_profile??'standard';
  const start=Date.now();audit.nativeCliInvocations++;audit.nativeRendererInvocations++;
  const nodeOptions=`--require="${path.join(ROOT,'toolkit-io-meter.cjs').replaceAll('\\','/')}"`;
  const result=spawnSync(process.execPath,args,{cwd:scratch,encoding:'utf8',windowsHide:true,timeout:180000,maxBuffer:8*1024*1024,env:{...process.env,ARCHIFY_QUALITY_PROFILE:quality,ARCHIFY_UPDATE_CHECK_DISABLED:'1',ARCHIFY_DIAGNOSTIC_FORMAT:'json',CHART_TOOLKIT_IO_LOG:meter,NODE_OPTIONS:nodeOptions}});
  let measurements=[];
  if(fs.existsSync(meter))measurements=readText(meter).trim().split('\n').filter(Boolean).map(line=>JSON.parse(line));
  audit.nativeProcesses=measurements.length;
  audit.nativeFsReadCalls=measurements.reduce((s,x)=>s+x.readFileSync+x.readFile+x.promiseReadFile,0);
  audit.nativeSuccessfulBytes=measurements.reduce((s,x)=>s+x.successfulBytes,0);
  audit.nativeFailedReads=measurements.reduce((s,x)=>s+x.failedReads,0);
  audit.nativeInvocation={command:`node render-${input.type}.mjs`,type:input.type,pin:PIN,qualityProfile:quality,elapsedMs:Date.now()-start,exitCode:result.status,processMeasurements:measurements,schemaCheckOwner:'Pinned renderer preflight; internal upstream validation invocation count is not measured.'};
  if(result.error||result.status!==0)throw new ToolkitError('native/render','Pinned native renderer failed',{exitCode:result.status,cause:result.error?.message,stderr:result.stderr?.slice(-6000),stdout:result.stdout?.slice(-2000)});
  if(!measurements.length)throw new ToolkitError('audit/native-meter','Native I/O audit was not produced');
  return readText(html);
}

async function renderPrepared(input,{outDir='artifacts',overwrite=false,audit,sourceFile=null,sourceSha256=null}={}) {
  const started=Date.now();audit??=auditBase();const readText=reader(audit);
  let png,receiptFile,scratchParent,scratch,nativeHtml=null,receipt,renderError;
  const prepareOutput=normalized=>{
    if(scratch)return;
    const output=confinedPath(outDir);png=confinedPath(path.join(outDir,normalized.id+'.png'));receiptFile=confinedPath(path.join(outDir,normalized.id+'.receipt.json'));
    for(const file of [png,receiptFile])if(fs.existsSync(file)&&!overwrite)throw new ToolkitError('output/exists','Output exists; choose another directory or explicitly pass --overwrite',{path:path.relative(root,file)});
    fs.mkdirSync(output,{recursive:true});confinedPath(outDir,{mustExist:true});
    scratchParent=renderScratchParent({create:true});
    scratch=fs.mkdtempSync(path.join(scratchParent,'run-'));confinedPathUnder(scratchParent,scratch,{mustExist:true});
  };
  try{
    const prepared=await prepareEnvelope(input,{audit,nativeSchemaCheck:normalized=>{
      prepareOutput(normalized);nativeHtml=nativeRender(normalized,scratch,readText,audit);
    }});
    input=prepared.input;const validation=prepared.validation;prepareOutput(input);
    if(DOCUMENT_TYPES.includes(input.type)){
      const model=documentModel(input),rasters=[];
      const capture=async(pageIndex,forceTwoPages=false)=>{
        const workspace=path.join(scratch,(forceTwoPages?'split-':'page-')+pageIndex);fs.mkdirSync(workspace);
        const file=path.join(workspace,'artifact.png');
        const raster=await renderStatic(input,{readText,screenshotPath:file,audit,pageIndex,forceTwoPages});
        return {file,raster};
      };
      let first,forced=false;
      try{first=await capture(1);}catch(error){if(error.code!=='document/bytes')throw error;forced=true;first=await capture(1,true);}
      rasters.push(first);
      const count=first.raster.geometry.document.pageCount;
      if(count===2)rasters.push(await capture(2,forced));
      if(rasters.reduce((sum,item)=>sum+item.raster.pngBytes,0)>32*1024*1024)throw new ToolkitError('document/bytes','The manuscript exceeds the total 32 MiB image-attachment budget',{text_preserved:true});
      if(rasters.some(item=>item.raster.geometry.document.pageCount!==count))throw new ToolkitError('document/integrity','The manuscript page plans differ; original source was not changed',{text_preserved:true});
      const rendered=rasters.reduce((sum,item)=>sum+(input.type==='table'?item.raster.geometry.document.tableRows:item.raster.geometry.document.visibleCharacters),0);
      if(rendered!==(input.type==='table'?model.rows.length:model.characters))throw new ToolkitError('document/integrity','The pages do not preserve the complete original content',{text_preserved:true});
      const pages=rasters.map(({file,raster},index)=>{
        const id=input.id+(index?'-p2':''),relative=path.join(outDir,id+'.png'),target=confinedPath(relative),receiptTarget=confinedPath(path.join(outDir,id+'.receipt.json'));
        for(const candidate of [target,receiptTarget])if(fs.existsSync(candidate)&&!overwrite)throw new ToolkitError('output/exists','Output exists; the complete manuscript was not overwritten');
        return {id,png:path.relative(root,target).split(path.sep).join('/'),receipt:path.relative(root,receiptTarget).split(path.sep).join('/'),document_id:input.id,page:index+1,page_count:count,file,raster,target,receiptTarget};
      });
      audit.totalObservedFsReadCalls=audit.wrapperFsReadCalls+audit.nativeFsReadCalls;audit.totalObservedSuccessfulBytes=audit.wrapperSuccessfulBytes+audit.nativeSuccessfulBytes;audit.nodeProcesses=1+audit.nativeProcesses;audit.nativeRasterInvocations=rasters.length+(forced?1:0);
      const images=pages.map(({id,png,receipt,document_id,page,page_count})=>({id,png,receipt,document_id,page,page_count}));
      for(const page of pages){
        const value={schemaVersion:1,ok:true,id:page.id,type:input.type,document_id:input.id,page:page.page,page_count:count,sourceFile,sourceSha256:sourceSha256??createHash('sha256').update(JSON.stringify(input)).digest('hex'),png:page.png,htmlDelivered:false,captionFields:[],validation,raster:page.raster,audit,elapsedMs:Date.now()-started,limits:['The source is rendered verbatim; factual accuracy is not established by layout checks.']};
        const temporaryReceipt=path.join(scratch,page.id+'.receipt.json');fs.writeFileSync(temporaryReceipt,JSON.stringify(value,null,2));page.temporaryReceipt=temporaryReceipt;page.value=value;
      }
      for(const page of pages){confinedPath(page.target);confinedPath(page.receiptTarget);fs.renameSync(page.file,page.target);fs.renameSync(page.temporaryReceipt,page.receiptTarget);}
      return {...pages[0].value,images};
    }
    const temporaryPng=path.join(scratch,'artifact.png');
    const raster=await renderStatic(input,{nativeHtml,readText,screenshotPath:temporaryPng,audit});
    audit.totalObservedFsReadCalls=audit.wrapperFsReadCalls+audit.nativeFsReadCalls;
    audit.totalObservedSuccessfulBytes=audit.wrapperSuccessfulBytes+audit.nativeSuccessfulBytes;
    audit.nodeProcesses=1+audit.nativeProcesses;
    receipt={schemaVersion:1,ok:true,id:input.id,type:input.type,sourceFile,sourceSha256:sourceSha256??createHash('sha256').update(JSON.stringify(input)).digest('hex'),png:path.relative(root,png).split(path.sep).join('/'),htmlDelivered:false,captionFields:['title','prototype','purpose','limits'],validation,raster,audit,elapsedMs:Date.now()-started,limits:['Static raster output does not preserve native interactivity.','Structural, source, and pixel checks do not prove factual correctness or instructional effectiveness.','Native HTML is a temporary implementation detail, removed after rendering.']};
    const temporaryReceipt=path.join(scratch,'receipt.json');fs.writeFileSync(temporaryReceipt,JSON.stringify(receipt,null,2));
    confinedPath(png);confinedPath(receiptFile);
    fs.renameSync(temporaryPng,png);fs.renameSync(temporaryReceipt,receiptFile);
  }catch(error){renderError=error;throw error;}
  finally{
    if(scratch){
      let phase='path_check';
      try{
        if(renderScratchParent()!==scratchParent)throw new ToolkitError('safety/cleanup','The owned scratch parent changed');
        const checked=confinedPathUnder(scratchParent,scratch,{mustExist:true});
        phase='scope_check';
        if(path.dirname(checked)!==scratchParent||!path.basename(checked).startsWith('run-'))throw new ToolkitError('safety/cleanup','Refusing to remove an unexpected scratch path');
        phase='remove';
        fs.rmSync(checked,{recursive:true,force:false,maxRetries:5,retryDelay:50});
      }catch(error){
        const cleanup={status:'failed',phase,code:cleanupCodes.has(error?.code)?error.code:'unknown'};
        // A secondary cleanup failure must not replace the original render error.
        if(renderError)renderError.details={...renderError.details,cleanup};
        else throw new ToolkitError(error instanceof ToolkitError&&cleanup.code!=='unknown'?cleanup.code:'safety/cleanup',
          'Chart scratch cleanup failed; inspect existing receipts before recovery and do not replay or overwrite them.',{cleanup});
      }
    }
  }
  return receipt;
}

export async function renderChart(input,options={}) {return renderPrepared(input,options);}
export async function renderFile(inputFile,options={}) {
  const audit=auditBase(),source=readEnvelope(inputFile,reader(audit));
  return renderPrepared(source.input,{...options,audit,sourceFile:source.sourceFile,sourceSha256:source.sourceSha256});
}

async function main(args) {
  if(!args.length||args[0]==='--help')return {usage:['node toolkit.mjs validate <input.json>','node toolkit.mjs render <input.json> [--out artifacts] [--overwrite]','node toolkit.mjs manifest'],root,types:SUPPORTED_TYPES,outputs:['PNG','JSON receipt'],modelApiCalls:0};
  const command=args.shift();
  if(command==='manifest'){if(args.length)throw new ToolkitError('cli/arguments','manifest accepts no arguments');return JSON.parse(fs.readFileSync(path.join(ROOT,'toolkit-manifest.json'),'utf8'));}
  if(!['validate','render'].includes(command))throw new ToolkitError('cli/command','Unknown command');
  const inputFile=args.shift();if(!inputFile)throw new ToolkitError('cli/input','An input JSON path is required');
  const options={};
  while(args.length){const flag=args.shift();if(flag==='--out'&&args.length)options.outDir=args.shift();else if(flag==='--overwrite')options.overwrite=true;else throw new ToolkitError('cli/arguments',`Unknown or incomplete argument: ${flag}`);}
  if(command==='render')return renderFile(inputFile,options);
  if(Object.keys(options).length)throw new ToolkitError('cli/arguments','validate accepts only an input path');
  const audit=auditBase(),source=readEnvelope(inputFile,reader(audit));
  return {...(await prepareEnvelope(source.input,{audit})).validation,sourceFile:source.sourceFile,audit};
}

if(process.argv[1]&&pathToFileURL(path.resolve(process.argv[1])).href===import.meta.url){
  try{console.log(JSON.stringify(await main(process.argv.slice(2)),null,2));}
  catch(error){console.log(JSON.stringify({ok:false,code:error.code??'internal/error',message:error.message,details:error.details??{}},null,2));process.exitCode=1;}
}
