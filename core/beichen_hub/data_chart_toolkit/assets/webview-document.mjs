import path from 'node:path';
import {randomBytes} from 'node:crypto';
import {ASSETS,ROOT,TYPES,ToolkitError} from './toolkit-validation.mjs';
import {css,header,table,specFor,basisNotes} from './toolkit-layout.mjs';
import {DOCUMENT_TYPES,documentModel} from './document-contract.mjs';

const json=value=>JSON.stringify(value).replaceAll('<','\\u003c').replaceAll('\u2028','\\u2028').replaceAll('\u2029','\\u2029');
const script=(source,nonce)=>`<script nonce="${nonce}">${source.replace(/<\/script/gi,'<\\/script')}</script>`;
const mindmapCss='.card-intro{display:block!important;overflow:visible!important;-webkit-line-clamp:unset!important}.toggle{display:none!important}#tree{padding-right:0!important;transform:none!important;transition:none!important}.card{border-radius:6px!important;box-shadow:none!important}';
const stillCss='*,*::before,*::after{animation:none!important;transition:none!important;caret-color:transparent!important}';
const footers={
  native:'\u56fa\u5b9a\u7248 Archify \u6e32\u67d3\u7ed3\u679c\u7684\u9759\u6001\u6295\u5f71\u3002\u56fe\u4e2d\u4e8b\u5b9e\u4e0e\u4f5c\u8005\u58f0\u660e\u4ecd\u9700\u4eba\u5de5\u6838\u67e5\u3002',
  mindmap:'\u56fa\u5b9a\u7248 MECE \u6a21\u677f\u7684\u9759\u6001\u6295\u5f71\u3002\u5206\u7c7b\u6811\u4e0d\u662f\u8bc1\u660e\u56fe\u3002',
  statistical:'\u7ed8\u56fe\u5f15\u64ce\uff1aVega-Lite 6.5.0 / Vega 6.4.0 / Vega-Embed 7.3.0\u3002\u6765\u6e90\u53ef\u9760\u6027\u4e0e\u7c7b\u522b\u542b\u4e49\u9700\u4eba\u5de5\u6838\u67e5\u3002',
};

function statisticalNumbers(input){
  if(!Array.isArray(input.data?.values))throw new ToolkitError('input/array','Statistical values must be an array');
  for(const row of input.data.values)if(!row||!(typeof row.y==='number'&&Number.isFinite(row.y))&&!(input.type==='line'&&row.y===null))throw new ToolkitError('input/number','Statistical values require finite numbers');
  if(input.type==='pie'&&!(typeof input.data.denominator?.value==='number'&&Number.isFinite(input.data.denominator.value)&&input.data.denominator.value>0))throw new ToolkitError('chart/denominator','The pie denominator must be positive');
}

// Only fixed local sources enter executable script tags. Author data stays JSON.
export function buildRenderDocument(input,{nativeHtml=null,readText,pageIndex=1,forceTwoPages=false}={}){
  if(DOCUMENT_TYPES.includes(input?.type)){
    if(typeof readText!=='function'||![1,2].includes(pageIndex))throw new ToolkitError('input/object','A fixed document and owned reader are required');
    const model=documentModel(input),nonce=randomBytes(18).toString('base64');
    const policy=`default-src 'none'; script-src 'nonce-${nonce}' 'unsafe-eval'; script-src-attr 'none'; style-src 'unsafe-inline'; font-src data:; img-src 'none'; connect-src 'none'; frame-src 'none'; object-src 'none'; media-src 'none'; worker-src 'none'; base-uri 'none'; form-action 'none'`;
    const custom=model.kind==='text_custom',layout=model.layout??{},font=custom?layout.font_size:24;
    const accent={ink:'#243237',teal:'#087b79',berry:'#9a3355'}[layout.accent]??'#243237';
    const styles=`*{box-sizing:border-box;animation:none!important;transition:none!important}html,body{margin:0;padding:0;background:#fff;color:#20262a}body{font-family:"Microsoft YaHei","Segoe UI",sans-serif;font-size:${font}px;line-height:${custom?layout.line_height:1.5};letter-spacing:0}#static-artifact{padding:${custom?0:40}px;background:#fff}#document-content{min-width:0;display:flow-root;${custom?'position:relative;':''}}.source-block{margin:0 0 ${custom?layout.paragraph_gap:16}px;min-width:0;break-inside:avoid}.source-block:last-child{margin-bottom:0}.source-text{white-space:break-spaces;overflow-wrap:anywhere;min-width:0;letter-spacing:0;text-align:${custom?layout.alignment:'left'}}.position-marker{font-size:22px;color:#59666b;font-variant-numeric:tabular-nums;white-space:pre-wrap;overflow-wrap:anywhere}.heading .source-text{font-size:${Math.max(32,font+8)}px;font-weight:700;line-height:1.3;color:${accent}}.subheading .source-text{font-size:${Math.max(28,font+4)}px;font-weight:650;color:${accent}}.quote{border-left:4px solid ${accent};padding-left:20px}.list_item{padding-left:20px}.source-table{border-collapse:collapse;width:100%;table-layout:fixed;font-size:22px;line-height:1.45}.source-table th,.source-table td{border:1px solid #9ca8ad;padding:12px 14px;vertical-align:top;text-align:left}.source-table th{background:#f0f4f5;font-weight:650}.column-unit{font-size:22px;color:#44545c;font-weight:400}.key-column{font-weight:650}.source-table tbody tr:nth-child(even){background:#f8fafb}${model.kind==='reading'?'.source-block{display:grid;grid-template-columns:104px minmax(0,1fr);gap:24px}':''}`;
    const payload={mode:'document',type:input.type,document:model,pageIndex,forceTwoPages};
    const tableStyle='.source-table{border-top:2px solid #26353a;border-bottom:2px solid #26353a}.source-table th,.source-table td{border:0;background:#fff}.source-table thead{border-bottom:1px solid #53666d}.source-table tbody tr:nth-child(even){background:#fff}';
    return {html:`<!doctype html><html lang="zh-CN"><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="${policy}"><style>${styles}${tableStyle}</style><script nonce="${nonce}" type="application/json" id="yichen-chart-document">${json(payload)}</script>${script(readText(path.join(ROOT,'document-page.js')),nonce)}</head><body></body></html>`};
  }
  if(!input||typeof input!=='object'||!TYPES.includes(input.type)||typeof readText!=='function')throw new ToolkitError('input/object','A fixed chart input and owned reader are required');
  for(const key of ['id','title','prototype','purpose','limits'])if(typeof input[key]!=='string')throw new ToolkitError('input/text','Chart captions must be text');
  const nonce=randomBytes(18).toString('base64');
  const policy=`default-src 'none'; script-src 'nonce-${nonce}' 'unsafe-eval'; script-src-attr 'none'; style-src 'unsafe-inline'; font-src data:; img-src 'none'; connect-src 'none'; frame-src 'none'; object-src 'none'; media-src 'none'; worker-src 'none'; base-uri 'none'; form-action 'none'`;
  const mode=nativeHtml!==null?'native':input.type==='mindmap'?'mindmap':'statistical';
  if(mode==='native'&&(!TYPES.slice(0,10).includes(input.type)||typeof nativeHtml!=='string'))throw new ToolkitError('input/native-type','Native HTML must belong to a fixed native chart');
  if(mode==='statistical'&&!['line','bar','pie'].includes(input.type))throw new ToolkitError('native/render','A native chart requires its fixed renderer document');
  const payload={mode,type:input.type,header:header(input),footer:`<p class="receipt-foot">${footers[mode]}</p>`};
  if(mode==='native')payload.nativeHtml=nativeHtml;
  else if(mode==='mindmap')payload.notes=basisNotes(input.data);
  else{
    statisticalNumbers(input);
    payload.table=table(input.type,input.data);payload.spec=specFor(input.type,input.data);
    if(input.type==='line')payload.expectedLineSegments=input.data.values.reduce((sum,row,index,rows)=>sum+(row.y!==null&&(index===0||rows[index-1].y===null)?1:0),0);
  }
  const data=`<script nonce="${nonce}" type="application/json" id="yichen-chart-document">${json(payload)}</script>`;
  const page=script(readText(path.join(ROOT,'webview-page.js')),nonce);
  const security=`<meta http-equiv="Content-Security-Policy" content="${policy}">${data}${page}`;
  const styles=`<style>${css}\n${stillCss}\n${mode==='mindmap'?mindmapCss:''}</style>`;
  if(mode==='mindmap'){
    let template=readText(path.join(ASSETS,'mece-decompose/template.html'));
    const token='const DATA = ',start=template.indexOf(token),end=template.indexOf('\n};',start)+3;
    if(start<0||end<3||!template.includes('<head>')||!template.includes('</head>'))throw new ToolkitError('runtime/template','The fixed mindmap template markers changed');
    JSON.parse(template.slice(start+token.length,end-1));
    template=template.slice(0,start)+token+json(input.data)+';'+template.slice(end);
    if((template.match(/<script\b/gi)||[]).length!==1)throw new ToolkitError('runtime/template','The fixed mindmap script boundary changed');
    template=template.replace(/<script>/i,`<script nonce="${nonce}">`);
    return {html:template.replace('<head>','<head><meta charset="utf-8">'+security).replace('</head>',styles+'</head>')};
  }
  const libraries=mode==='statistical'?['vega','vega-lite','vega-embed'].map(name=>script(readText(path.join(ASSETS,`charts/${name}.min.js`)),nonce)).join(''):'';
  return {html:`<!doctype html><html lang="zh-CN"><head><meta charset="utf-8">${security}${styles}${libraries}</head><body></body></html>`};
}
