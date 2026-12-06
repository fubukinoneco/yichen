(function(){
  'use strict';
  const nativePost=window.ipc&&typeof window.ipc.postMessage==='function'?window.ipc.postMessage.bind(window.ipc):null;
  let phase='loading',announced=null,browserError=false,externalRequest=false;
  const audit={browserDocuments:1,browserExternalRequests:0,templateInvocations:0,vegaCompileInvocations:0,browserLibraryScripts:0};
  const fixedErrors=new Set(['render/browser','render/geometry','render/size','chart/line-gap','runtime/template']);
  const post=value=>{if(nativePost)nativePost(JSON.stringify(value));};
  const fail=code=>{if(phase==='error')return;phase='error';post({phase:'error',code:fixedErrors.has(code)?code:'render/browser'});};
  const problem=code=>{const error=new Error(code);error.chartCode=code;throw error;};
  window.addEventListener('error',event=>{event.preventDefault();browserError=true;fail('render/browser');},true);
  window.addEventListener('unhandledrejection',event=>{event.preventDefault();browserError=true;fail('render/browser');});
  window.addEventListener('securitypolicyviolation',()=>{externalRequest=true;fail('render/browser');});
  const blocked=()=>{externalRequest=true;fail('render/browser');throw new Error('render/browser');};
  for(const name of ['fetch','XMLHttpRequest','WebSocket','EventSource','Worker','SharedWorker']){
    try{Object.defineProperty(window,name,{value:blocked,writable:false,configurable:false});}catch{}
  }
  try{Object.defineProperty(navigator,'sendBeacon',{value:blocked,writable:false,configurable:false});}catch{}

  let config;
  try{config=JSON.parse(document.getElementById('yichen-chart-document').textContent);}catch{fail('render/browser');return;}
  const timers=[];
  const nativeTimeout=window.setTimeout.bind(window),nativeClearTimeout=window.clearTimeout.bind(window);
  if(config.mode==='mindmap')window.setTimeout=function(callback,delay,...args){const handle=nativeTimeout(callback,delay,...args);timers.push(handle);return handle;};

  function cssValueSafe(value){
    const withoutUrls=value.replace(/url\(\s*(?:"([^"\r\n]*)"|'([^'\r\n]*)'|([^)'"\r\n]*))\s*\)/gi,(_all,double,single,bare)=>{
      const target=(double??single??bare).trim();
      return /^#[A-Za-z_][A-Za-z0-9_.:-]*$/.test(target)||/^data:font\/woff2;base64,[A-Za-z0-9+/]+=*$/i.test(target)?'':'unsafe-resource:';
    });
    return !/\\|url\s*\(|(?:https?|file|data|blob|javascript|vbscript|unsafe-resource):|\/\/|@import|expression\s*\(|image-set\s*\(|image\s*\(|src\s*\(|-moz-binding|behavior\s*:/i.test(withoutUrls);
  }

  function cleanStyle(source){
    const sheet=new CSSStyleSheet();
    sheet.replaceSync(source);
    function cleanRules(parent){
      const remove=(index,rule)=>parent.deleteRule(rule.keyText??index);
      for(let index=parent.cssRules.length-1;index>=0;index--){
        const rule=parent.cssRules[index];
        if(rule.type===3||rule.type===10||rule.href){remove(index,rule);continue;}
        if(rule.style){
          for(const name of Array.from(rule.style))if(!cssValueSafe(rule.style.getPropertyValue(name)))rule.style.removeProperty(name);
        }
        if(rule.cssRules)cleanRules(rule);
        const prelude=rule.cssText.slice(0,Math.max(0,rule.cssText.indexOf('{')));
        if(!cssValueSafe(prelude))remove(index,rule);
      }
    }
    cleanRules(sheet);
    const notices=(source.match(/\/\*[\s\S]*?\*\//g)||[]).join('\n');
    return notices+'\n'+Array.from(sheet.cssRules,rule=>rule.cssText).join('\n');
  }

  function nativeProjection(html){
    const parsed=new DOMParser().parseFromString(html,'text/html');
    const primary=parsed.querySelector('.diagram-container > svg');
    if(!primary)problem('render/geometry');
    for(const original of parsed.querySelectorAll('style')){
      const clean=cleanStyle(original.textContent);
      if(clean){const style=document.createElement('style');style.textContent=clean;document.head.append(style);}
    }
    const svg=document.importNode(primary,true);
    const allowed=new Set(['svg','g','defs','path','rect','circle','ellipse','line','polyline','polygon','text','tspan','textpath','marker','pattern','lineargradient','radialgradient','stop','clippath','mask','filter','fegaussianblur','feoffset','feblend','fecolormatrix','feflood','fecomposite','femerge','femergenode','fedropshadow','title','desc','use']);
    for(const element of [svg,...svg.querySelectorAll('*')]){
      const name=element.localName.toLowerCase();
      if(name==='a'){element.replaceWith(...element.childNodes);continue;}
      if(!allowed.has(name)||element.namespaceURI!=='http://www.w3.org/2000/svg'){element.remove();continue;}
      for(const attr of Array.from(element.attributes)){
        const key=attr.name.toLowerCase();
        if(key.startsWith('on')||key==='xml:base'||key==='src'||key==='srcset')element.removeAttributeNode(attr);
        else if((key==='href'||key==='xlink:href')&&!/^#[A-Za-z_][A-Za-z0-9_.:-]*$/.test(attr.value))element.removeAttributeNode(attr);
        else if(key!=='style'&&/url\s*\(/i.test(attr.value)&&!cssValueSafe(attr.value))element.removeAttributeNode(attr);
      }
      if(element.style)for(const key of Array.from(element.style))if(!cssValueSafe(element.style.getPropertyValue(key)))element.style.removeProperty(key);
    }
    const box=(svg.getAttribute('viewBox')||'').trim().split(/[\s,]+/).map(Number);
    if(box.length!==4||!box.every(Number.isFinite)||box[2]<=0||box[3]<=0)problem('render/geometry');
    if(box[2]>3120||box[3]>10000)problem('render/size');
    svg.classList.add('chart-svg');svg.style.width=box[2]+'px';svg.style.height=box[3]+'px';
    return {svg,width:Math.max(1280,Math.ceil(box[2])+80)};
  }

  function article(content,notes=''){
    const element=document.createElement('article');element.id='static-artifact';
    element.innerHTML=config.header+'<figure id="chart-content"'+(config.mode==='native'?' class="diagram-container"':'')+'></figure>'+notes+config.footer;
    if(content)element.querySelector('#chart-content').append(content);
    document.body.replaceChildren(element);return element;
  }

  async function settle(){
    await document.fonts.ready;
    await new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)));
    if(config.mode==='mindmap')window.redrawLinks();
  }

  function measure(){
    const element=document.querySelector('#static-artifact'),plot=document.querySelector('#chart-content');
    if(!element||!plot)problem('render/geometry');
    const a=element.getBoundingClientRect(),p=plot.getBoundingClientRect();
    const invalid=Array.from(plot.querySelectorAll('[x],[y],[width],[height],[d],[points],[transform]')).some(item=>Array.from(item.attributes).some(attr=>/^(x|y|width|height|d|points|transform)$/.test(attr.name)&&/\b(?:NaN|Infinity)\b/.test(attr.value)));
    const geometry={width:Math.ceil(a.width),height:Math.ceil(a.height),plot:{x:p.x-a.x,y:p.y-a.y,width:p.width,height:p.height},svgCount:plot.querySelectorAll('svg').length,svgTexts:plot.querySelectorAll('svg text').length,svgShapes:plot.querySelectorAll('svg path,svg rect,svg circle,svg line').length,mindmapCards:plot.querySelectorAll('.card').length,linePathMoveCommands:Array.from(plot.querySelectorAll('.mark-line path')).reduce((sum,item)=>sum+(item.getAttribute('d')?.match(/M/g)?.length??0),0),invalidCoordinates:invalid,overflow:element.scrollWidth>a.width+1};
    if(![geometry.width,geometry.height,...Object.values(geometry.plot)].every(Number.isFinite)||geometry.width<1280||geometry.width>3200||geometry.height<=0||geometry.height>12000||geometry.plot.width<=0||geometry.plot.height<=0||geometry.plot.x<0||geometry.plot.y<0||geometry.plot.x+geometry.plot.width>geometry.width+1||geometry.plot.y+geometry.plot.height>geometry.height+1||geometry.overflow||geometry.invalidCoordinates||!geometry.svgCount||(!geometry.svgTexts&&!geometry.mindmapCards)||!geometry.svgShapes)problem('render/geometry');
    if(config.type==='line'){
      if(geometry.linePathMoveCommands<config.expectedLineSegments)problem('chart/line-gap');
      geometry.expectedLineSegments=config.expectedLineSegments;
    }
    if(browserError||externalRequest)problem('render/browser');
    return geometry;
  }

  window.__YICHEN_CHART_VIEWPORT_APPLIED__=async function(){
    if(phase!=='waiting'){fail('render/geometry');return;}
    phase='resizing';
    try{
      await settle();if(phase==='error')return;
      const geometry=measure();
      if(geometry.width!==announced.width||geometry.height!==announced.height)problem('render/geometry');
      phase='ready';post({phase:'ready',geometry,browserErrors:[],externalRequests:[],audit:{...audit}});
    }catch(error){fail(error?.chartCode);}
  };

  async function initialize(){
    if(phase!=='loading')return;
    try{
      document.documentElement.dataset.theme='light';document.documentElement.dataset.motion='still';
      let element,width=1280;
      if(config.mode==='native'){
        const projection=nativeProjection(config.nativeHtml);width=projection.width;element=article(projection.svg);
      }else if(config.mode==='mindmap'){
        if(typeof window.setAll!=='function'||typeof window.redrawLinks!=='function')problem('runtime/template');
        window.setAll(true);const tree=document.getElementById('tree');if(!tree)problem('runtime/template');
        element=article(tree,config.notes);window.redrawLinks();
        window.setTimeout=nativeTimeout;for(const timer of timers)nativeClearTimeout(timer);
        if(tree.scrollWidth>3120||tree.scrollHeight>9000)problem('render/size');
        width=Math.max(1280,tree.scrollWidth+80);audit.templateInvocations=1;
      }else if(config.mode==='statistical'){
        const plot=document.createElement('div');plot.id='plot';element=article(plot,config.table);
        if(typeof window.vegaEmbed!=='function')problem('render/browser');
        const result=await window.vegaEmbed('#plot',config.spec,{actions:false,renderer:'svg'});
        window.__chartView=result.view;audit.vegaCompileInvocations=1;audit.browserLibraryScripts=3;
      }else problem('render/browser');
      element.style.width=width+'px';
      await settle();if(phase==='error')return;
      announced=measure();phase='waiting';post({phase:'layout',width:announced.width,height:announced.height,geometry:announced});
    }catch(error){fail(error?.chartCode);}
  }
  if(document.readyState==='loading')document.addEventListener('DOMContentLoaded',initialize,{once:true});else void initialize();
})();
