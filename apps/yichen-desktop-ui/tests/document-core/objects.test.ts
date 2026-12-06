import { requiredFixture } from "./test-assertions.js";
import test from 'node:test';
import assert from 'node:assert/strict';
import { elementText, mechanicalOutput, makeSemantic, semanticOf, duplicateObject, makeLeafAnchor, leafOf, walkElements, hasLeafReferences } from '../../src/tools/document-core/objects.js';
import { type ElementData } from '../../src/tools/document-core/contracts.js';
test('merge preserves original whitespace and adds only a newline between original object outputs',()=>{
  const a=makeSemantic({labels:['visual A'],output:'  A\nA2  '});
  const b=makeSemantic({labels:['visual B'],output:'B\n'});
  const source=[a,b];
  const merged=makeSemantic({children:source});
  assert.equal(semanticOf(merged)?.output,'  A\nA2  \nB\n');
  assert.deepEqual(semanticOf(merged)?.children,source);
  assert.notEqual(semanticOf(merged)?.children,source);
  assert.equal(mechanicalOutput([{value:'A',bold:true},{value:' B',italic:true}]),'A B');
});
test('duplicating nested known semantic objects produces independent identities and keeps output',()=>{
  const nested=makeSemantic({children:[makeSemantic({output:'child'})],output:'parent'});
  const copy=duplicateObject(nested);
  assert.notEqual(copy.id,nested.id);
  assert.equal(semanticOf(copy)?.objectId,copy.id);
  assert.equal(semanticOf(copy)?.output,'parent');
  assert.notEqual(requiredFixture(semanticOf(copy)?.children[0]).id,requiredFixture(semanticOf(nested)?.children[0]).id);
});
test('leaf labels survive text export without expanding sidecar content',()=>{
  const ref=makeLeafAnchor('leaf-a','anchor-a','补充记录');
  assert.equal(elementText([ref]),'〔补充记录〕');
  assert.equal(leafOf({...ref,extension:{...ref.extension as object,version:2}}),null);
});

test('control projection includes editable children once without wrapper or placeholder duplicates',()=>{
  const controlled:ElementData={type:'text',value:'Wrapper duplicate',valueList:[{value:'Label duplicate'}],control:{type:'text',value:[{value:'A',bold:true},{value:' B'}]}};
  const empty:ElementData={type:'control',value:'Placeholder duplicate',control:{type:'text',value:null,placeholder:'Not document text'}};
  assert.equal(elementText([{value:'Start '},controlled,empty,{value:' End'}]),'Start A B End');
  assert.equal(mechanicalOutput([{value:'Start '},controlled,empty,{value:' End'}]),'Start A B End');
  const semantic=makeSemantic({output:'First'});
  const another=makeSemantic({output:'Second'});
  assert.equal(mechanicalOutput([{value:'Prefix'},{type:'control',value:'Ignored',control:{type:'text',value:[semantic,another]}}]),'Prefix\nFirst\nSecond');
});

test('shared traversal covers controls once and private semantic source only when explicitly requested',()=>{
  const semantic=makeSemantic({id:'semantic',children:[{id:'semantic-source',value:'Source'}],output:'Visible'});
  const unknown:ElementData={id:'unknown',value:'Fallback',extension:{kind:'future.module',children:[{id:'opaque-child',value:'Raw source'}]}};
  const elements:ElementData[]=[{id:'control',type:'control',value:'',control:{type:'text',value:[{id:'child',value:'Text'},semantic,unknown]}},
    {id:'table',type:'table',value:'',trList:[{tdList:[{value:[{id:'table-control',value:'',control:{type:'text',value:[{id:'table-child',value:'Cell'}]}}]}]}]}];
  const seen:string[]=[];
  walkElements(elements,element=>{if(element.id)seen.push(element.id);});
  assert.deepEqual(seen,['control','child','semantic','unknown','table','table-control','table-child']);
  const sourceSeen:string[]=[];
  walkElements(elements,element=>{if(element.id)sourceSeen.push(element.id);},{includeSemanticChildren:true});
  assert.deepEqual(sourceSeen,['control','child','semantic','semantic-source','unknown','table','table-control','table-child']);
  const copy=duplicateObject(requiredFixture(elements[0]));
  const ids:string[]=[];
  walkElements([copy],element=>{if(element.id)ids.push(element.id);},{includeSemanticChildren:true});
  assert.equal(new Set(ids).size,ids.length);
  assert.equal(ids.length,5);
  assert.deepEqual(requiredFixture((copy.control as {value:ElementData[]}).value[2]).extension,unknown.extension);
});

test('leaf reference scanning is structural and does not inspect arbitrary opaque text fields',()=>{
  const semantic=makeSemantic({children:[{value:'',control:{type:'text',value:[makeLeafAnchor('leaf','anchor','Leaf')]}}]});
  assert.equal(hasLeafReferences({header:[],main:[semantic],footer:[]}),true);
  const opaque:ElementData={value:'Fallback',extension:{kind:'future.module',url:'yichen-leaf:raw',children:[makeLeafAnchor('leaf','anchor','Raw')]}};
  assert.equal(hasLeafReferences({header:[],main:[opaque],footer:[]}),false);
  const future={...semantic,extension:{...semantic.extension as object,version:2}};
  assert.equal(hasLeafReferences({header:[],main:[future],footer:[]}),false);
});
