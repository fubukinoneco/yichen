(function(){
  'use strict';
  const post=value=>window.ipc?.postMessage(JSON.stringify(value));
  let phase='loading',announced,failed=false;
  const fail=(code,diagnostics=[])=>{if(failed)return;failed=true;phase='error';post({phase:'error',code:['document/too-large','document/integrity','render/size'].includes(code)?code:'render/browser',...(diagnostics.length?{diagnostics}: {})});};
  const problem=code=>{throw Object.assign(new Error(code),{chartCode:code});};
  window.addEventListener('error',event=>{event.preventDefault();fail('render/browser');},true);
  window.addEventListener('unhandledrejection',event=>{event.preventDefault();fail('render/browser');});
  window.addEventListener('securitypolicyviolation',()=>fail('render/browser'));
  const blocked=()=>{fail('render/browser');throw new Error('render/browser');};
  for(const name of ['fetch','XMLHttpRequest','WebSocket','EventSource','Worker','SharedWorker'])try{Object.defineProperty(window,name,{value:blocked,writable:false,configurable:false});}catch{}
  try{Object.defineProperty(navigator,'sendBeacon',{value:blocked,writable:false,configurable:false});}catch{}
  let config;
  try{config=JSON.parse(document.getElementById('yichen-chart-document').textContent);}catch{fail();return;}
  const model=config.document,limit=Math.min(12000,8192,Math.floor(64*1024*1024/(model.width*4)));
  const settle=async()=>{await document.fonts.ready;await new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)));};
  const article=document.createElement('article');article.id='static-artifact';article.style.width=model.width+'px';
  const content=document.createElement('main');content.id='document-content';article.append(content);
  const pages=[];
  const height=()=>Math.ceil(article.getBoundingClientRect().height);
  function textBlock(block){
    const row=document.createElement('section');row.className='source-block '+block.role;
    if(model.kind==='reading'){
      const position=document.createElement('div');position.className='position-marker';position.textContent=block.position;row.append(position);
    }
    const text=document.createElement('div');text.className='source-text';text.textContent=block.text;
    row.append(text);return row;
  }
  function tableHead(table){
    const head=document.createElement('thead'),row=document.createElement('tr');
    for(const column of model.columns){
      const cell=document.createElement('th');cell.dataset.columnId=column.id;if(column.key)cell.className='key-column';
      const label=document.createElement('div');label.className='source-text column-label';label.textContent=column.label;cell.append(label);
      if(column.unit!==undefined){const unit=document.createElement('div');unit.className='source-text column-unit';unit.textContent=column.unit;cell.append(unit);}
      row.append(cell);
    }
    head.append(row);table.append(head);const body=document.createElement('tbody');table.append(body);return body;
  }
  function tableRow(row){
    const element=document.createElement('tr');element.dataset.rowId=row.id;
    row.cells.forEach((value,index)=>{const cell=document.createElement('td');cell.className='source-text'+(model.columns[index].key?' key-column':'');cell.dataset.null=String(value===null);cell.textContent=value===null?'':String(value);element.append(cell);});return element;
  }
  function putPage(units){
    content.replaceChildren();
    if(model.kind==='table'){const table=document.createElement('table');table.className='source-table';const body=tableHead(table);for(const unit of units)body.append(tableRow(unit));content.append(table);}
    else for(const unit of units){
      const element=textBlock(unit);
      if(model.kind==='text_custom'){Object.assign(element.style,{position:'absolute',left:unit.x+'px',top:unit.y+'px',width:unit.width+'px',height:unit.height+'px',margin:'0'});element.dataset.blockIndex=String(unit.blockIndex);}
      content.append(element);
    }
  }
  function verifyPlan(){
    if(pages.length<1||pages.length>2)problem('document/too-large');
    if(model.kind==='table'){
      const rows=pages.flat();if(rows.length!==model.rows.length||rows.some((row,index)=>row.id!==model.rows[index].id||JSON.stringify(row.cells)!==JSON.stringify(model.rows[index].cells)))problem('document/integrity');
    }else{
      const chunks=pages.flat();
      for(let index=0;index<model.blocks.length;index++){
        const source=model.blocks[index],pieces=chunks.filter(chunk=>chunk.blockIndex===index);
        if(!pieces.length||pieces.map(piece=>piece.text).join('')!==source.text)problem('document/integrity');
      }
      if(chunks.some((chunk,index)=>index&&chunk.blockIndex<chunks[index-1].blockIndex))problem('document/integrity');
    }
  }
  function plan(){
    const units=model.kind==='table'?model.rows:model.blocks.map((block,blockIndex)=>({...block,blockIndex}));
    if(model.kind==='text_custom'){
      content.style.height=model.layout.height+'px';putPage(units);
      const diagnostics=[];
      for(const element of content.children){const box=element.getBoundingClientRect(),textBox=element.querySelector('.source-text').getBoundingClientRect();if(textBox.bottom>box.bottom+1||textBox.right>box.right+1||element.scrollHeight>box.height+1||element.scrollWidth>box.width+1)diagnostics.push({code:'document/text-overflow',path:'/data/layout/blocks/'+element.dataset.blockIndex});}
      if(diagnostics.length)throw Object.assign(new Error('document/integrity'),{chartCode:'document/integrity',diagnostics:diagnostics.slice(0,128)});
      if(model.layout.height<=limit&&!config.forceTwoPages){pages.push(units);return;}
      let split;
      const candidates=[...new Set(units.map(unit=>unit.y+unit.height))].sort((a,b)=>a-b);
      for(const boundary of candidates){
        if(boundary>limit||model.layout.height-boundary>limit||boundary>=model.layout.height)continue;
        if(units.some(unit=>unit.y<boundary&&unit.y+unit.height>boundary))continue;
        const first=units.filter(unit=>unit.y+unit.height<=boundary),second=units.filter(unit=>unit.y>=boundary);
        if(!first.length||!second.length||first.some((unit,index)=>unit.blockIndex!==index))continue;
        split=boundary;if(!config.forceTwoPages||boundary>=model.layout.height/2)break;
      }
      if(split===undefined)problem('document/too-large');
      pages.push(units.filter(unit=>unit.y+unit.height<=split),units.filter(unit=>unit.y>=split).map(unit=>({...unit,y:unit.y-split})));
      config.pageHeights=[split,model.layout.height-split];return;
    }
    putPage(units);
    if(height()<=limit&&!config.forceTwoPages){pages.push(units);return;}
    const target=config.forceTwoPages?Math.min(limit,Math.max(200,Math.ceil(height()/2))):limit;
    let first=[],remaining=[...units];
    while(remaining.length){
      const unit=remaining.shift();first.push(unit);putPage(first);
      if(height()<=target)continue;
      first.pop();putPage(first);
      if(model.kind==='table'){remaining.unshift(unit);break;}
      const chars=Array.from(unit.text);let low=0,high=chars.length;
      while(low<high){const mid=Math.ceil((low+high)/2);putPage([...first,{...unit,text:chars.slice(0,mid).join('')}]);if(height()<=target)low=mid;else high=mid-1;}
      if(low>0){first.push({...unit,text:chars.slice(0,low).join('')});if(low<chars.length)remaining.unshift({...unit,text:chars.slice(low).join('')});}
      else remaining.unshift(unit);
      break;
    }
    if(!first.length||!remaining.length)problem('document/too-large');
    putPage(first);if(height()>limit)problem('document/too-large');
    putPage(remaining);if(height()>limit)problem('document/too-large');
    pages.push(first,remaining);
  }
  function measure(){
    const page=pages[config.pageIndex-1];if(!page)problem('document/integrity');
    const a=article.getBoundingClientRect(),p=content.getBoundingClientRect();
    const expected=model.kind==='table'?[...model.columns.flatMap(column=>[column.label,...(column.unit===undefined?[]:[column.unit])]),...page.flatMap(row=>row.cells.map(value=>value===null?'':String(value)))]:page.map(block=>block.text);
    const texts=Array.from(content.querySelectorAll('.source-text'));
    if(texts.length!==expected.length||texts.some((element,index)=>element.textContent!==expected[index]))problem('document/integrity');
    const layoutErrors=[];
    const overflow=article.scrollWidth>a.width+1||texts.some(element=>{
      const box=element.getBoundingClientRect();return box.x<p.x-1||box.y<p.y-1||box.right>p.right+1||box.bottom>p.bottom+1||element.scrollWidth>box.width+1;
    });
    if(model.kind==='text_custom')for(const element of content.children){
      const box=element.getBoundingClientRect(),text=element.querySelector('.source-text'),textBox=text.getBoundingClientRect();
      if(textBox.bottom>box.bottom+1||textBox.right>box.right+1||element.scrollHeight>box.height+1||element.scrollWidth>box.width+1)layoutErrors.push({code:'document/text-overflow',path:'/data/layout/blocks/'+element.dataset.blockIndex});
    }
    const minimumFontSize=Math.min(...texts.map(element=>parseFloat(getComputedStyle(element).fontSize)));
    const geometry={width:Math.ceil(a.width),height:Math.ceil(a.height),plot:{x:p.x-a.x,y:p.y-a.y,width:p.width,height:p.height},svgCount:0,svgTexts:0,svgShapes:0,mindmapCards:0,linePathMoveCommands:0,invalidCoordinates:false,overflow,
      document:{kind:model.kind,pageIndex:config.pageIndex,pageCount:pages.length,sourceUnits:model.kind==='table'?model.rows.length:model.blocks.length,visibleUnits:page.length,textNodes:texts.length,sourceCharacters:model.characters,visibleCharacters:expected.reduce((sum,text)=>sum+Array.from(text).length,0),minimumFontSize,contentComplete:true,contentExact:true,tableColumns:model.kind==='table'?model.columns.length:0,tableRows:model.kind==='table'?page.length:0,headerCount:model.kind==='table'?model.columns.length:0,positionMarkers:model.kind==='reading'?page.length:0}};
    if(layoutErrors.length)throw Object.assign(new Error('document/integrity'),{chartCode:'document/integrity',diagnostics:layoutErrors.slice(0,128)});
    if(overflow||geometry.height>limit||geometry.height<=0||p.width<=0||p.height<=0||minimumFontSize<22)problem('document/integrity');
    return geometry;
  }
  window.__YICHEN_CHART_VIEWPORT_APPLIED__=async()=>{
    if(phase!=='waiting'){fail('document/integrity');return;}
    phase='resizing';try{await settle();if(failed)return;const geometry=measure();if(JSON.stringify(geometry)!==JSON.stringify(announced))problem('document/integrity');phase='ready';post({phase:'ready',geometry,browserErrors:[],externalRequests:[],audit:{browserDocuments:1,browserExternalRequests:0,templateInvocations:0,vegaCompileInvocations:0,browserLibraryScripts:0}});}catch(error){fail(error.chartCode,error.diagnostics);}
  };
  async function initialize(){
    try{
      document.body.replaceChildren(article);await settle();if(failed)return;plan();verifyPlan();putPage(pages[config.pageIndex-1]);if(model.kind==='text_custom')content.style.height=(config.pageHeights?.[config.pageIndex-1]??model.layout.height)+'px';await settle();if(failed)return;
      announced=measure();phase='waiting';post({phase:'layout',width:announced.width,height:announced.height,geometry:announced});
    }catch(error){fail(error.chartCode,error.diagnostics);}
  }
  if(document.readyState==='loading')document.addEventListener('DOMContentLoaded',initialize,{once:true});else void initialize();
})();
