export const DOCUMENT_TYPES=Object.freeze(['text_custom','reading','table']);
export const DOCUMENT_BUDGET=Object.freeze({minWidth:1280,maxWidth:3200,maxHeight:12000,scale:2,maxBytes:32*1024*1024,maxEdge:16384,maxPixels:64*1024*1024,maxPages:2});
export const pageHeightLimit=width=>Math.min(DOCUMENT_BUDGET.maxHeight,Math.floor(DOCUMENT_BUDGET.maxEdge/2),Math.floor(DOCUMENT_BUDGET.maxPixels/(width*4)));
const record=value=>value!==null&&typeof value==='object'&&!Array.isArray(value);
const identifier=value=>typeof value==='string'&&/^[A-Za-z][A-Za-z0-9_-]{0,79}$/.test(value);

// Collect independent problems in one bounded, content-free diagnostic receipt.
export function documentModel(input){
  const diagnostics=[];let count=0;
  const error=(code,path)=>{count++;if(diagnostics.length<128)diagnostics.push({code:'document/'+code,path});};
  const object=(value,path,keys)=>{
    if(!record(value)){error('object',path);return false;}
    if(Object.keys(value).some(key=>!keys.includes(key)))error('unsupported-field',path);
    return true;
  };
  const list=(value,path,max)=>{if(!Array.isArray(value)||!value.length||value.length>max){error('array',path);return false;}return true;};
  const string=(value,path,max,{empty=false}={})=>{if(typeof value!=='string'||(!empty&&!value.length)||Array.from(value).length>max){error('text',path);return false;}return true;};
  if(!object(input,'/',['id','type','data']))return finish();
  if(typeof input.id!=='string'||!/^[a-z][a-z0-9_-]{0,76}$/.test(input.id)||/^(con|prn|aux|nul|com[1-9]|lpt[1-9])$/.test(input.id))error('id','/id');
  if(!DOCUMENT_TYPES.includes(input.type))error('type','/type');
  const data=input.data;
  if(!object(data,'/data',input.type==='table'?['columns','rows','layout']:['source','layout']))return finish();
  let width=1280;
  if(data.layout!==undefined&&object(data.layout,'/data/layout',input.type==='text_custom'?['width','height','font_size','line_height','paragraph_gap','alignment','accent','blocks']:input.type==='reading'?['width','refs']:['width'])){
    if(data.layout.width!==undefined){width=data.layout.width;if(!Number.isSafeInteger(width)||width<1280||width>3200)error('width','/data/layout/width');}
  }
  if(input.type==='table'){
    const columns=[],rows=[],ids=new Set();
    if(list(data.columns,'/data/columns',12))data.columns.forEach((column,index)=>{
      const path='/data/columns/'+index;
      if(!object(column,path,['id','label','unit','key']))return;
      if(!identifier(column.id))error('id',path+'/id');
      if(ids.has(column.id))error('duplicate-id',path+'/id');ids.add(column.id);
      string(column.label,path+'/label',4000);
      if(column.unit!==undefined)string(column.unit,path+'/unit',4000,{empty:true});
      if(column.key!==undefined&&typeof column.key!=='boolean')error('boolean',path+'/key');
      columns.push({...column});
    });
    ids.clear();let characters=0;
    if(list(data.rows,'/data/rows',4096))data.rows.forEach((row,index)=>{
      const path='/data/rows/'+index;
      if(!object(row,path,['id','cells']))return;
      if(!identifier(row.id))error('id',path+'/id');
      if(ids.has(row.id))error('duplicate-id',path+'/id');ids.add(row.id);
      if(!Array.isArray(row.cells)||row.cells.length!==data.columns?.length)error('cell-count',path+'/cells');
      if(Array.isArray(row.cells))row.cells.forEach((cell,col)=>{
        if(typeof cell==='string'){string(cell,path+'/cells/'+col,250000,{empty:true});characters+=Array.from(cell).length;}
        else if(cell!==null&&(typeof cell!=='number'||!Number.isFinite(cell)))error('cell-value',path+'/cells/'+col);
        else if(cell!==null)characters+=String(cell).length;
      });
      rows.push({...row});
    });
    if(characters>250000)error('source-size','/data/rows');
    return finish({kind:'table',width,columns,rows,characters});
  }
  const source=data.source,paragraphs=[],byId=new Map();let characters=0;
  if(object(source,'/data/source',['position_axis','paragraphs'])){
    if(source.position_axis!==undefined&&!['paragraph','media'].includes(source.position_axis))error('position-axis','/data/source/position_axis');
    if(list(source.paragraphs,'/data/source/paragraphs',4096))source.paragraphs.forEach((paragraph,index)=>{
      const path='/data/source/paragraphs/'+index;
      if(!object(paragraph,path,['id','text','position']))return;
      if(!identifier(paragraph.id))error('id',path+'/id');
      if(byId.has(paragraph.id))error('duplicate-id',path+'/id');
      if(!string(paragraph.text,path+'/text',250000))return;
      if(source.position_axis==='media'||paragraph.position!==undefined)string(paragraph.position,path+'/position',80);
      const item={...paragraph,index,offset:characters,length:Array.from(paragraph.text).length};
      characters+=item.length;paragraphs.push(item);byId.set(item.id,item);
    });
  }
  if(characters>250000)error('source-size','/data/source/paragraphs');
  if(!paragraphs.some(p=>p.text.trim()))error('empty-source','/data/source/paragraphs');
  const layout=record(data.layout)?data.layout:{},blocks=[];
  if(input.type==='text_custom'){
    if(!record(data.layout))error('object','/data/layout');
    if(layout.width===undefined)error('width','/data/layout/width');
    if(!Number.isSafeInteger(layout.height)||layout.height<1||layout.height>12000)error('height','/data/layout/height');
    for(const [key,min,max]of [['font_size',22,40],['line_height',1.25,1.8],['paragraph_gap',8,40]]){
      const value=layout[key];if(value!==undefined&&(typeof value!=='number'||!Number.isFinite(value)||value<min||value>max||(key!=='line_height'&&!Number.isSafeInteger(value))))error('layout-number','/data/layout/'+key);
    }
    if(layout.alignment!==undefined&&!['left','center'].includes(layout.alignment))error('alignment','/data/layout/alignment');
    if(layout.accent!==undefined&&!['ink','teal','berry'].includes(layout.accent))error('accent','/data/layout/accent');
    const ids=new Set();
    if(list(layout.blocks,'/data/layout/blocks',8192))layout.blocks.forEach((block,index)=>{
      const path='/data/layout/blocks/'+index;
      if(!object(block,path,['id','order','role','ref','x','y','width','height']))return;
      if(!identifier(block.id))error('id',path+'/id');
      if(ids.has(block.id))error('duplicate-id',path+'/id');ids.add(block.id);
      if(block.order!==index+1)error('order',path+'/order');
      if(!['heading','subheading','body','quote','list_item'].includes(block.role))error('role',path+'/role');
      let valid=true;
      for(const key of ['x','y','width','height'])if(!Number.isSafeInteger(block[key])||block[key]<(key==='x'||key==='y'?0:1)||block[key]>12000){error('block-bounds',path+'/'+key);valid=false;}
      if(valid&&(block.x+block.width>width||block.y+block.height>layout.height))error('block-bounds',path);
      if(valid&&blocks.some(other=>block.x<other.x+other.width&&block.x+block.width>other.x&&block.y<other.y+other.height&&block.y+block.height>other.y))error('overlap',path);
      blocks.push({...block,path:path+'/ref'});
    });
  }else{
    if(layout.refs!==undefined){if(list(layout.refs,'/data/layout/refs',8192))layout.refs.forEach((ref,index)=>blocks.push({role:'body',ref,path:'/data/layout/refs/'+index}));}
    else paragraphs.forEach(p=>blocks.push({role:'body',ref:{paragraph_id:p.id},path:'/data/source/paragraphs/'+p.index}));
  }
  const coverage=new Map(paragraphs.map(p=>[p.id,[]]));let previousEnd=0;
  for(const block of blocks){
    const {ref,path}=block;
    if(!object(ref,path,['paragraph_id','start','end']))continue;
    const paragraph=byId.get(ref.paragraph_id);
    if(!paragraph){error('missing-reference',path+'/paragraph_id');continue;}
    const start=ref.start??0,end=ref.end??paragraph.length;
    if(!Number.isSafeInteger(start)||!Number.isSafeInteger(end)||start<0||end<=start||end>paragraph.length){error('range',path);continue;}
    const ranges=coverage.get(paragraph.id);
    if(ranges.some(range=>start<range.end&&end>range.start))error('duplicate',path);
    if(paragraph.offset+start<previousEnd)error('order',path);
    previousEnd=paragraph.offset+end;ranges.push({start,end});
    Object.assign(block,{paragraph_id:paragraph.id,start,end,text:Array.from(paragraph.text).slice(start,end).join(''),position:source.position_axis==='media'?paragraph.position:String(paragraph.index+1)});
    delete block.path;
  }
  for(const paragraph of paragraphs){
    let cursor=0;for(const range of coverage.get(paragraph.id).sort((a,b)=>a.start-b.start)){if(range.start>cursor)error('omission','/data/source/paragraphs/'+paragraph.index);cursor=Math.max(cursor,range.end);}
    if(cursor<paragraph.length)error('omission','/data/source/paragraphs/'+paragraph.index);
  }
  return finish({kind:input.type,width,paragraphs,blocks,characters,position_axis:source?.position_axis??'paragraph',layout:{font_size:24,line_height:1.5,paragraph_gap:16,alignment:'left',accent:'ink',...layout}});

  function finish(model){
    if(count)throw Object.assign(new Error('The document contract has invalid fields or incomplete source references; repair all reported paths without rewriting the source.'),{code:'document/invalid',details:{diagnostics,error_count:count,truncated:count>diagnostics.length,text_preserved:true}});
    return model;
  }
}

export function validateDocument(input){
  const model=documentModel(input);
  return {ok:true,type:input.type,engine:'fixed-document',structure:{characters:model.characters,...(model.kind==='table'?{rows:model.rows.length,columns:model.columns.length}:{paragraphs:model.paragraphs.length,references:model.blocks.length,sourceComplete:true})},limits:['Original content is retained verbatim. Layout validation does not establish factual accuracy.']};
}
