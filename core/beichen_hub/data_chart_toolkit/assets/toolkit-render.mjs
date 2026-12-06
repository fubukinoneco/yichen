import fs from 'node:fs';
import path from 'node:path';
import {spawnSync} from 'node:child_process';
import {ToolkitError} from './toolkit-validation.mjs';
import {ordinaryDriveSpelling} from './toolkit-paths.mjs';
import {buildRenderDocument} from './webview-document.mjs';
import {DOCUMENT_TYPES,DOCUMENT_BUDGET,documentModel} from './document-contract.mjs';

const helperErrors=new Set(['render/timeout','render/size','render/geometry','render/browser','render/blank-pixels','chart/line-gap','runtime/template','output/exists','document/too-large','document/integrity','document/bytes']);
// Private fixed diagnostics do not expand the public error mapping.
const nativeDiagnosticErrors=new Set(['runtime/browser-exit-timeout','runtime/browser-exit-observer',
  'job_exit_timeout','job_status_failed','job_terminate_failed','render/denied']);
const finite=value=>typeof value==='number'&&Number.isFinite(value);
const integer=value=>Number.isSafeInteger(value)&&value>=0;

export function decodeRendererReceipt(result,png,{document:expectedDocument=null,pageIndex=1}={}){
  if(result.error||result.signal)throw new ToolkitError('render/browser','The fixed native chart helper did not complete');
  let receipt;
  try{receipt=JSON.parse(result.stdout);}catch{throw new ToolkitError('render/browser','The fixed native chart helper returned an invalid receipt');}
  if(result.status!==0||receipt?.ok!==true){
    const code=receipt?.schema_version===1&&helperErrors.has(receipt.error)?receipt.error:'render/browser';
    const details=receipt?.schema_version===1&&receipt?.ok===false&&nativeDiagnosticErrors.has(receipt.error)
      ?{native_error:receipt.error}:{};
    if(expectedDocument&&['document/integrity','document/too-large','document/bytes'].includes(code)){
      details.text_preserved=true;
      if(Array.isArray(receipt.diagnostics))details.diagnostics=receipt.diagnostics.filter(item=>item?.code==='document/text-overflow'&&/^\/data\/layout\/blocks\/[0-9]{1,4}$/.test(item.path)).slice(0,128).map(({code,path})=>({code,path}));
    }
    throw new ToolkitError(code,code==='output/exists'
      ?'The unique chart output path already exists; rendering stopped without overwriting or retrying.'
      :'The fixed native chart helper failed',details);
  }
  const {geometry:g,pixels:p,runtime:r,audit:a}=receipt;
  const d=g?.document;
  const validContent=expectedDocument?d?.kind===expectedDocument.kind&&d.pageIndex===pageIndex&&[1,2].includes(d.pageCount)&&d.pageIndex<=d.pageCount&&
    ['sourceUnits','visibleUnits','textNodes','sourceCharacters','visibleCharacters','tableColumns','tableRows','headerCount','positionMarkers'].every(key=>integer(d[key]))&&
    d.sourceUnits===(expectedDocument.kind==='table'?expectedDocument.rows.length:expectedDocument.blocks.length)&&d.sourceCharacters===expectedDocument.characters&&
    d.visibleUnits>0&&d.textNodes>0&&d.contentComplete===true&&d.contentExact===true&&finite(d.minimumFontSize)&&d.minimumFontSize>=22&&
    g.svgCount===0&&g.svgTexts===0&&g.svgShapes===0&&g.mindmapCards===0&&g.linePathMoveCommands===0&&g.expectedLineSegments===undefined&&
    (d.kind==='table'?d.tableColumns===expectedDocument.columns.length&&d.tableRows===d.visibleUnits&&d.headerCount===d.tableColumns&&d.positionMarkers===0&&d.textNodes>=d.tableColumns*(d.tableRows+1):d.tableColumns===0&&d.tableRows===0&&d.headerCount===0&&d.textNodes===d.visibleUnits&&d.visibleCharacters>0&&d.visibleCharacters<=d.sourceCharacters&&d.positionMarkers===(d.kind==='reading'?d.visibleUnits:0)):
    !d&&g?.svgCount>0&&g.svgShapes>0&&(g.svgTexts>0||g.mindmapCards>0);
  if(receipt.schema_version!==1||!g||!p||!r||!a||
    ![g.width,g.height,...['x','y','width','height'].map(key=>g.plot?.[key])].every(finite)||
    g.width<1280||g.width>3200||g.height<=0||g.height>12000||g.plot.x<0||g.plot.y<0||g.plot.width<=0||g.plot.height<=0||
    g.plot.x+g.plot.width>g.width+1||g.plot.y+g.plot.height>g.height+1||g.invalidCoordinates!==false||g.overflow!==false||
    !['svgCount','svgTexts','svgShapes','mindmapCards','linePathMoveCommands'].every(key=>integer(g[key]))||
    !validContent||
    !['width','height','bytes','non_white_pixels','color_buckets'].every(key=>integer(p[key]))||
    p.bytes!==png.length||p.non_white_pixels<1||p.color_buckets<3||
    !finite(r.scale_factor)||r.scale_factor<=0||r.scale_factor>4||
    (expectedDocument&&(r.scale_factor!==2||p.bytes>DOCUMENT_BUDGET.maxBytes||p.width>DOCUMENT_BUDGET.maxEdge||p.height>DOCUMENT_BUDGET.maxEdge||p.width*p.height>DOCUMENT_BUDGET.maxPixels))||
    p.width!==Math.round(g.width*r.scale_factor)||p.height!==Math.round(g.height*r.scale_factor)||
    typeof r.version!=='string'||!/^\d+(?:\.\d+){3}(?: beta| dev| canary)?$/.test(r.version)||
    !['fixed_version','bundled_preview','system_registered'].includes(r.distribution_mode)||
    a.browserDocuments!==1||a.browserExternalRequests!==0||
    !['templateInvocations','vegaCompileInvocations','browserLibraryScripts'].every(key=>integer(a[key])))
    throw new ToolkitError('render/geometry','The fixed native chart helper returned invalid measurements');
  return {geometry:{width:g.width,height:g.height,plot:{x:g.plot.x,y:g.plot.y,width:g.plot.width,height:g.plot.height},
    ...Object.fromEntries(['svgCount','svgTexts','svgShapes','mindmapCards','linePathMoveCommands','invalidCoordinates','overflow'].map(key=>[key,g[key]])),
    ...(integer(g.expectedLineSegments)?{expectedLineSegments:g.expectedLineSegments}:{}),...(expectedDocument?{document:{...d}}:{})},
    pixels:{...Object.fromEntries(['width','height','bytes','non_white_pixels','color_buckets'].map(key=>[key,p[key]]))},
    runtime:{version:r.version,distribution_mode:r.distribution_mode,scale_factor:r.scale_factor},
    audit:Object.fromEntries(['browserDocuments','browserExternalRequests','templateInvocations','vegaCompileInvocations','browserLibraryScripts'].map(key=>[key,a[key]]))};
}

export async function renderStatic(input,{nativeHtml,readText,screenshotPath,audit,pageIndex=1,forceTwoPages=false}){
  const configuredProgram=process.env.CHART_TOOLKIT_PROGRAM_ROOT??'',configuredHelper=process.env.CHART_TOOLKIT_RENDERER??'';
  const ordinaryProgram=ordinaryDriveSpelling(configuredProgram),ordinaryHelper=ordinaryDriveSpelling(configuredHelper);
  const expectedHelper=path.join(ordinaryProgram,'runtime','data-chart','yichen-data-chart-renderer.exe');
  const short=expectedHelper.length<240;
  const program=short?ordinaryProgram:configuredProgram,helper=short?ordinaryHelper:configuredHelper;
  if(!path.isAbsolute(configuredProgram)||!path.isAbsolute(configuredHelper)||
    path.resolve(ordinaryHelper)!==expectedHelper||!fs.statSync(helper,{throwIfNoEntry:false})?.isFile())
    throw new ToolkitError('runtime/renderer','The fixed bundled native chart helper is unavailable');
  const workspace=path.dirname(screenshotPath),document=path.join(workspace,'document.html'),capture=path.join(workspace,'capture.png');
  const expectedDocument=DOCUMENT_TYPES.includes(input.type)?documentModel(input):null;
  const {html}=buildRenderDocument(input,{nativeHtml,readText,pageIndex,forceTwoPages});
  fs.writeFileSync(document,html,{flag:'wx'});
  // The existing host runner owns cancellation and process-tree exit. The fixed
  // helper owns its 45-second deadline; it is not a separate execution service.
  const environment=Object.fromEntries(Object.entries(process.env).filter(([key])=>!key.toUpperCase().startsWith('WEBVIEW2_')));
  let policy;
  try{policy=JSON.parse(fs.readFileSync(path.join(program,'runtime','data-chart','runtime-selection.json'),'utf8'));}catch{throw new ToolkitError('runtime/renderer','The bundled chart runtime selection policy is unavailable');}
  if(policy.schema_version!==1||policy.platform!=='windows-x86_64'||!['system_registered','fixed_version','bundled_preview'].includes(policy.distribution_mode))throw new ToolkitError('runtime/renderer','The bundled chart runtime selection policy is invalid');
  if(['fixed_version','bundled_preview'].includes(policy.distribution_mode))environment.WEBVIEW2_BROWSER_EXECUTABLE_FOLDER=path.join(program,'runtime','webview2');
  const result=spawnSync(helper,[],{cwd:workspace,windowsHide:true,encoding:'utf8',maxBuffer:64*1024,timeout:60000,env:environment,
    input:JSON.stringify({schema_version:1,document_path:document,output_path:capture,workspace_root:workspace,program_root:program})});
  const stat=fs.lstatSync(capture,{throwIfNoEntry:false});
  const decoderOptions={document:expectedDocument,pageIndex};
  if(result.status!==0||result.error||result.signal||!stat?.isFile())decodeRendererReceipt(result,Buffer.alloc(0),decoderOptions);
  if(!stat?.isFile()||stat.isSymbolicLink()||stat.nlink!==1||stat.size>(expectedDocument?DOCUMENT_BUDGET.maxBytes:128*1024*1024))throw new ToolkitError(expectedDocument?'document/bytes':'render/size','The native PNG is missing or exceeds its budget',{text_preserved:!!expectedDocument});
  const png=fs.readFileSync(capture);
  if(png.length<24||!png.subarray(0,8).equals(Buffer.from([137,80,78,71,13,10,26,10])))throw new ToolkitError('render/blank-pixels','The native chart helper did not produce PNG');
  const raster=decodeRendererReceipt(result,png,decoderOptions);
  if(png.readUInt32BE(16)!==raster.pixels.width||png.readUInt32BE(20)!==raster.pixels.height)throw new ToolkitError('render/geometry','The PNG dimensions differ from the native receipt');
  if(input.type==='line'){
    const expected=input.data.values.reduce((sum,row,index,rows)=>sum+(row.y!==null&&(index===0||rows[index-1].y===null)?1:0),0);
    if(raster.geometry.expectedLineSegments!==expected||raster.geometry.linePathMoveCommands<expected)throw new ToolkitError('chart/line-gap','Rendered line connects across missing data');
  }
  Object.assign(audit,raster.audit,{nativeRasterInvocations:1,browserStage:'complete'});
  fs.renameSync(capture,screenshotPath);
  const {audit:_pageAudit,...measurements}=raster;
  return {...measurements,browserErrors:[],externalRequests:[],pngBytes:png.length};
}
