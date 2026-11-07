import path from 'node:path';
import {pathToFileURL} from 'node:url';
import {DOCUMENT_TYPES,validateDocument} from './document-contract.mjs';
export {DOCUMENT_TYPES} from './document-contract.mjs';

export const NATIVE_TYPES = Object.freeze(['architecture','workflow','sequence','dataflow','lifecycle','erd','class','tree','timeline','waterfall']);
export const TYPES = Object.freeze([...NATIVE_TYPES,'mindmap','line','bar','pie']);
export const SUPPORTED_TYPES=Object.freeze([...TYPES,...DOCUMENT_TYPES]);
export const PIN = '81c6be8d87090670c45d08a8f97f9d29c5af0bec';
export const ROOT = import.meta.dirname;
export const VENDOR = path.join(ROOT,'vendor/archify');
export const ASSETS = path.join(ROOT,'vendor');

export class ToolkitError extends Error {
  constructor(code,message,details={}) { super(message); this.name='ToolkitError'; this.code=code; this.details=details; }
}
const fail=(code,message,details)=>{throw new ToolkitError(code,message,details);};
const object=(x,p)=>{if(!x||typeof x!=='object'||Array.isArray(x))fail('input/object',`${p} must be an object`);};
const text=(x,p,max=4000)=>{if(typeof x!=='string'||!x.trim()||x.length>max)fail('input/text',`${p} must be nonempty text of at most ${max} characters`);};
const array=(x,p,max=150)=>{if(!Array.isArray(x)||!x.length||x.length>max)fail('input/array',`${p} must contain 1..${max} items`);};
const finite=(x,p)=>{if(typeof x!=='number'||!Number.isFinite(x))fail('input/number',`${p} must be a finite number`);};
const unique=(items,p,key='id')=>{const ids=new Set(); for(const row of items){text(row[key],`${p}.${key}`,180);if(ids.has(row[key]))fail('graph/duplicate-id',`${p} has duplicate ${key}: ${row[key]}`);ids.add(row[key]);}return ids;};

export function normalizeEnvelope(input) {
  const result=structuredClone(input),d=result?.data;
  if(!d||!NATIVE_TYPES.includes(result.type))return result;
  d.meta??={};d.meta.title??=result.title;d.meta.output??='native.html';
  if(result.type==='architecture'&&Array.isArray(d.components)&&d.components.some(c=>c.pos===undefined&&(c.row===undefined||c.col===undefined))){
    d.layout??={mode:'grid',cols:3,cellW:180,cellH:80,gapX:100,gapY:100};
    const cols=d.layout.cols??4;
    d.components.forEach((c,i)=>{if(c.pos===undefined){c.row??=Math.floor(i/cols);c.col??=i%cols;}});
  }
  if(result.type==='sequence'&&Array.isArray(d.messages))d.messages.forEach((m,i)=>{m.y??=170+i*70;});
  return result;
}

function refs(items,ids,p,fields=['from','to']) {
  if(!items)return;
  for(const [i,row] of items.entries())for(const field of fields){
    if(row[field]!==undefined&&!ids.has(row[field]))fail('graph/missing-reference',`${p}[${i}].${field} does not identify a node`,{value:row[field]});
  }
  if(items.every(row=>row.id!==undefined))unique(items,p);
}

function acyclic(nodes,parent,p) {
  const byId=new Map(nodes.map(n=>[n.id,n]));
  const finished=new Set();
  for(const node of nodes){
    const visiting=new Set();let cursor=node;
    while(cursor&&!finished.has(cursor.id)){
      if(visiting.has(cursor.id))fail('graph/cycle',`${p} contains a parent cycle at ${cursor.id}`);
      visiting.add(cursor.id);cursor=byId.get(cursor[parent]);
    }
    for(const id of visiting)finished.add(id);
  }
}

function nativeStructure(type,d) {
  const mapping={architecture:['components','connections'],workflow:['nodes','edges'],sequence:['participants','messages'],dataflow:['nodes','flows'],lifecycle:['states','transitions'],erd:['entities','relationships'],class:['types','relationships'],tree:['nodes'],timeline:['events'],waterfall:['spans']};
  const [nodeKey,edgeKey]=mapping[type];const nodes=d[nodeKey];
  array(nodes,nodeKey,150);const ids=unique(nodes,nodeKey);
  if(edgeKey)refs(d[edgeKey],ids,edgeKey);
  if(d.mainPath)for(const id of d.mainPath)if(!ids.has(id))fail('graph/main-path',`mainPath references missing node ${id}`);
  if(type==='workflow'||type==='timeline'){
    if(d.lanes){const lanes=unique(d.lanes,'lanes');refs(nodes,lanes,nodeKey,['lane']);}
  }
  if(type==='tree'||type==='waterfall'){
    refs(nodes,ids,nodeKey,['parent']);acyclic(nodes,'parent',nodeKey);
    if(type==='tree'&&nodes.filter(n=>n.parent===undefined).length!==1)fail('graph/tree-root','tree must have exactly one root');
  }
  if(type==='waterfall')for(const span of nodes){
    finite(span.start,`spans.${span.id}.start`);finite(span.duration,`spans.${span.id}.duration`);
    if(span.start<0||span.duration<0)fail('graph/span-range','waterfall start and duration must be nonnegative');
    if(span.parent){const parent=nodes.find(n=>n.id===span.parent);const slack=1e-9;
      if(span.start<parent.start-slack||span.start+span.duration>parent.start+parent.duration+slack)fail('graph/span-parent',`span ${span.id} lies outside its parent`);
    }
  }
  if(type==='erd'){
    const fields=new Map(nodes.map(n=>[n.id,new Set((n.attributes??[]).map(a=>a.name))]));
    for(const n of nodes){unique(n.attributes??[],`entities.${n.id}.attributes`,'name');
      for(const a of n.attributes??[])if(a.references){const split=a.references.indexOf('.');const entity=a.references.slice(0,split),field=a.references.slice(split+1);
        if(split<1||!fields.get(entity)?.has(field))fail('graph/foreign-key',`attribute ${n.id}.${a.name} references missing field ${a.references}`);
      }
    }
  }
  return {nodes:nodes.length,edges:edgeKey?d[edgeKey]?.length??0:null};
}

function nativeInputPreflight(d) {
  // Static overrides and lossy JSON values need schema checks before snapshotting.
  let requiresSchemaCheck=d.meta.output!=='native.html'||d.meta.animation!==undefined;
  const seen=new WeakSet();
  const scan=(v)=>{
    if(v===null)return;
    if(typeof v!=='object'){
      if(!['string','number','boolean'].includes(typeof v)||(typeof v==='number'&&!Number.isFinite(v)))requiresSchemaCheck=true;
      return;
    }
    if(seen.has(v)){requiresSchemaCheck=true;return;}seen.add(v);
    if(Array.isArray(v)){for(let i=0;i<v.length;i++)if(!(i in v))requiresSchemaCheck=true;}
    else if(![Object.prototype,null].includes(Object.getPrototypeOf(v)))requiresSchemaCheck=true;
    for(const [k,x]of Object.entries(v)){
      if(k==='brand'&&x!==undefined&&x!==null)fail('safety/brand-disabled','Brand capture is not enabled in this offline adapter');
      scan(x);
    }
  };
  scan(d);return requiresSchemaCheck;
}

function mindmap(d) {
  const ids=new Set();let parents=0;
  function visit(n,depth){
    object(n,'mindmap node');if(depth>8)fail('graph/depth','mindmap depth must not exceed 8');
    text(n.id,'node.id',100);if(!/^[A-Za-z][A-Za-z0-9_-]*$/.test(n.id))fail('graph/id','mindmap IDs must be safe ASCII identifiers');
    if(ids.has(n.id))fail('graph/duplicate-id',`duplicate mindmap ID ${n.id}`);ids.add(n.id);
    if(ids.size>100)fail('graph/size','mindmap must not exceed 100 nodes');
    text(n.label,'node.label',180);text(n.intro,'node.intro',1800);
    if(!Array.isArray(n.children))fail('graph/children',`node ${n.id} needs a children array`);
    if(n.children.length){parents++;object(n.basis,`node ${n.id}.basis`);for(const k of ['type','logic','why'])text(n.basis[k],`basis.${k}`,1800);
      const labels=new Set();for(const child of n.children){if(labels.has(child.label))fail('graph/duplicate-label',`duplicate sibling label under ${n.id}`);labels.add(child.label);}
    }else if(n.basis!==null&&n.basis!==undefined)object(n.basis,'leaf basis');
    if(n.basis?.superseded!==null&&n.basis?.superseded!==undefined){object(n.basis.superseded,'basis.superseded');text(n.basis.superseded.type,'basis.superseded.type',180);}
    n.children.forEach(c=>visit(c,depth+1));
  }
  visit(d,0);return {nodes:ids.size,parentsWithBasis:parents};
}

function statistics(type,d) {
  object(d,'data');for(const k of ['source','unit'])text(d[k],`data.${k}`,600);
  array(d.values,'data.values',100);
  const keys=new Set();let nulls=0,previous;
  if(type!=='pie')for(const k of ['xLabel','yLabel'])text(d[k],`data.${k}`,180);
  if(type==='line'&&!['temporal','quantitative','ordinal'].includes(d.xType))fail('chart/x-type','line xType must be temporal, quantitative, or ordinal');
  for(const [i,row]of d.values.entries()){
    object(row,`values[${i}]`);if(type==='line'&&d.xType==='quantitative')finite(row.x,`values[${i}].x`);else text(row.x,`values[${i}].x`,180);
    if(keys.has(String(row.x)))fail('chart/duplicate-x',`duplicate category/time ${row.x}`);keys.add(String(row.x));
    if(row.y===null&&type==='line')nulls++;else finite(row.y,`values[${i}].y`);
    if(type==='pie'&&row.y<0)fail('chart/negative-pie','pie values must be nonnegative');
    if(type==='line'&&d.xType!=='ordinal'){
      let order=row.x;
      if(d.xType==='temporal'){
        if(!/^\d{4}-\d{2}-\d{2}(?:T\d{2}:\d{2}:\d{2}(?:\.\d{1,3})?(?:Z|[+-]\d{2}:\d{2}))?$/.test(row.x)||!Number.isFinite(Date.parse(row.x)))fail('chart/date','temporal x must be an ISO date or timestamp with explicit timezone');
        const [year,month,day]=row.x.slice(0,10).split('-').map(Number),calendar=new Date(Date.UTC(year,month-1,day));
        if(calendar.getUTCFullYear()!==year||calendar.getUTCMonth()!==month-1||calendar.getUTCDate()!==day)fail('chart/date','temporal x contains an invalid calendar date');
        order=Date.parse(row.x);
      }
      if(previous!==undefined&&order<=previous)fail('chart/order','line temporal/quantitative x must be strictly increasing');previous=order;
    }
  }
  if(type==='line'&&nulls===d.values.length)fail('chart/no-values','line needs at least one observed y value');
  if(type==='pie'){
    object(d.denominator,'data.denominator');text(d.denominator.label,'denominator.label',600);finite(d.denominator.value,'denominator.value');
    if(d.denominator.value<=0)fail('chart/denominator','pie denominator must be positive');
    if(d.exhaustive!==true||d.mutuallyExclusive!==true)fail('chart/pie-scope','pie requires explicit exhaustive:true and mutuallyExclusive:true declarations');
    const total=d.values.reduce((s,row)=>s+row.y,0);
    if(Math.abs(total-d.denominator.value)>Math.max(1,d.denominator.value)*1e-9)fail('chart/pie-total','pie values must sum to the declared denominator',{total,denominator:d.denominator.value});
    return {rows:d.values.length,total,denominator:d.denominator.value,declaredExhaustive:true,declaredMutuallyExclusive:true};
  }
  return {rows:d.values.length,nulls,zeroBaseline:true,...(type==='line'?{missingPolicy:'break-paths-show-domains',...(d.xType==='temporal'?{temporalTimezone:'UTC',temporalTicks:d.values.length<=12?'explicit source instants':'automatic, requested count 12'}:{})}:{aggregation:'identity, never count rows'})};
}

async function nativeSchema(type,data,audit) {
  if(audit)audit.adapterNativeSchemaChecks++;
  try{const {validateSchema}=await import(pathToFileURL(path.join(VENDOR,'renderers/shared/validator.mjs')).href);validateSchema(type,data);}
  catch(error){if(error instanceof ToolkitError)throw error;fail('native/schema',error.message,{diagnostics:error.archifyDiagnostics??error.diagnostics??[]});}
}

async function validateNormalizedEnvelope(input,{nativeSchemaCheck,audit}={}) {
  object(input,'input');text(input.id,'id',80);
  if(!/^[a-z][a-z0-9_-]{0,79}$/.test(input.id)||/^(con|prn|aux|nul|com[1-9]|lpt[1-9])$/i.test(input.id))fail('input/id','id must be a portable lower-case filename identifier');
  if(!SUPPORTED_TYPES.includes(input.type))fail('input/type',`type must be one of: ${SUPPORTED_TYPES.join(', ')}`);
  if(DOCUMENT_TYPES.includes(input.type))return validateDocument(input);
  for(const k of ['title','prototype','purpose','limits'])text(input[k],k,k==='title'?180:4000);
  object(input.data,'data');
  if(NATIVE_TYPES.includes(input.type)){
    if(input.data.diagram_type!==input.type)fail('input/native-type','data.diagram_type must match envelope.type');
    const requiresSchemaCheck=nativeInputPreflight(input.data);
    let schemaChecked=false;
    if(!nativeSchemaCheck||requiresSchemaCheck){await nativeSchema(input.type,input.data,audit);schemaChecked=true;}
    if(nativeSchemaCheck){
      try{await nativeSchemaCheck(input);}
      catch(error){
        // Recheck only failed renders to retain the adapter's schema/graph diagnostics.
        if(error.code!=='native/render')throw error;
        if(!schemaChecked)await nativeSchema(input.type,input.data,audit);
        nativeStructure(input.type,input.data);throw error;
      }
    }
    return {ok:true,type:input.type,engine:'archify',pin:PIN,structure:nativeStructure(input.type,input.data),limits:['Schema/reference checks do not prove the diagram is true or the visual layout is clear.']};
  }
  const result=input.type==='mindmap'?mindmap(input.data):statistics(input.type,input.data);
  return {ok:true,type:input.type,engine:input.type==='mindmap'?'mece-decompose':'vega-lite',structure:result,limits:input.type==='pie'?['Exhaustiveness and mutual exclusivity are explicit author declarations, not facts inferred by software.']:['Structural validity does not establish source reliability, meaning, or learning effectiveness.']};
}

export async function prepareEnvelope(input,options={}) {
  if(options.audit)options.audit.adapterNormalizationPasses++;
  input=normalizeEnvelope(input);
  return {input,validation:await validateNormalizedEnvelope(input,options)};
}

export async function validateEnvelope(input) {
  return (await prepareEnvelope(input)).validation;
}
