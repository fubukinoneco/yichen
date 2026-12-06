import { requiredFixture } from "./test-assertions.js";
import test from 'node:test';
import assert from 'node:assert/strict';
import { clone, type ElementData } from '../../src/tools/document-core/contracts.js';
import { makeSemantic, semanticOf } from '../../src/tools/document-core/objects.js';
import { constructionFromLegacy, constructionSvg, createSemanticNode, mechanicalRule, type SemanticConstruction } from '../../src/tools/document-core/semantic-construction.js';
import { editableObjectFields, nearestObjectField, updateObjectField } from '../../src/tools/document-core/object-fields.js';
import { assertInkObject, inkOf, inkSvg, inkText, makeInk, type InkSlot } from '../../src/tools/document-core/ink-object.js';

const simple=(text='A',id='field_a')=>{
  const construction:SemanticConstruction={version:1,width:320,height:100,nodes:[{...createSemanticNode('slot'),id,x:16,y:12,width:200,height:60,text}],rule:{version:1,parts:[{kind:'ref',nodeId:id}]}};
  return makeSemantic({id:'object_a',construction,width:160});
};
const source=(children:ElementData[])=>{
  const seed=semanticOf(makeSemantic({layout:'stack',children}))!;
  seed.construction=constructionFromLegacy(seed,400);seed.construction.rule=mechanicalRule(seed.construction.nodes);
  return makeSemantic({...seed,width:400});
};
const slot=(id='slot_one',text='Typed text'):InkSlot=>({id,label:'文字槽',text,x:20,y:30,width:160,height:48,fontSize:16,color:'#223344'});

test('field geometry follows object display dimensions, not screen coordinates or paper rows',()=>{
  const element=simple();const fields=editableObjectFields(element);
  assert.equal(fields.length,1);assert.equal(requiredFixture(fields[0]).x,10);assert.equal(requiredFixture(fields[0]).y,7.5);
  assert.equal(requiredFixture(fields[0]).width,96);assert.equal(requiredFixture(fields[0]).height,27);
  assert.equal(nearestObjectField(element,{x:12,y:12})?.id,requiredFixture(fields[0]).id);
  assert.equal(nearestObjectField(element,{x:NaN,y:12}),null);
});

test('plain source runs edit their actual values while preserving formatting and opaque sibling data',()=>{
  const element=source([{id:'bold',value:'Bold',bold:true,groupIds:['kept']},{id:'italic',value:'Italic',italic:true,privateExtra:{raw:true}}]);
  const before=clone(element),fields=editableObjectFields(element);assert.equal(fields.length,2);
  const next=updateObjectField(element,requiredFixture(fields[1]).id,'Replaced');
  assert.deepEqual(element,before);
  assert.deepEqual(semanticOf(next)!.children[0],semanticOf(before)!.children[0]);
  assert.deepEqual(semanticOf(next)!.children[1],{id:'italic',value:'Replaced',italic:true,privateExtra:{raw:true}});
  assert.equal(semanticOf(next)!.output,'BoldReplaced');assert.equal(semanticOf(next)!.fallbackText,'BoldReplaced');
});

test('source controls, links, and table cells remain structurally editable without flattening',()=>{
  const control:ElementData={value:'wrapper',control:{value:[{id:'control_text',value:'Control',bold:true}]}};
  const table:ElementData={type:'table',value:'',trList:[{tdList:[{value:[{type:'hyperlink',value:'',url:'https://example.com',valueList:[{id:'cell_text',value:'Cell',italic:true}]}]}]}]};
  const element=source([control,table]);const fields=editableObjectFields(element);
  const cell=fields.find(field=>field.text==='Cell')!;const next=updateObjectField(element,cell.id,'New cell');
  const updated=requiredFixture(semanticOf(next)!.children[1]).trList as {tdList:{value:ElementData[]}[]}[];
  assert.equal(requiredFixture((requiredFixture(requiredFixture(requiredFixture(updated[0]).tdList[0]).value[0]).valueList as ElementData[])[0]).value,'New cell');
  assert.equal(requiredFixture(requiredFixture(requiredFixture(updated[0]).tdList[0]).value[0]).url,'https://example.com');
  assert.deepEqual(semanticOf(next)!.children[0],control);
});

test('nested text fields hit their actual scaled location and update every semantic cache inner-to-outer',()=>{
  const inner=simple('Inner','inside'),outer=source([inner]);
  const fields=editableObjectFields(outer);assert.equal(fields.length,1);
  const field=nearestObjectField(outer,{x:requiredFixture(fields[0]).x+2,y:requiredFixture(fields[0]).y+2})!;
  const next=updateObjectField(outer,field.id,'New inner');
  assert.equal(semanticOf(next)!.output,'New inner');
  assert.equal(semanticOf(semanticOf(next)!.children[0])!.output,'New inner');
  assert.equal(semanticOf(semanticOf(next)!.children[0])!.fallbackText,'New inner');
  assert.equal(next.id,outer.id);assert.equal(requiredFixture(semanticOf(next)!.children[0]).id,inner.id);
});

test('legacy semantic sources retain their authoritative output while future construction uses its saved fallback',()=>{
  const legacy=makeSemantic({output:'Actual output'});semanticOf(legacy)!.fallbackText='Different legacy fallback';
  assert.equal(semanticOf(source([legacy]))!.output,'Actual output');
  const future=simple('Future output');(semanticOf(future)!.construction as {version:number}).version=2;
  semanticOf(future)!.fallbackText='Saved future fallback';
  assert.equal(semanticOf(source([future]))!.output,'Saved future fallback');
  assert.deepEqual(editableObjectFields(source([future])),[]);
});

test('unknown extension and construction versions are never turned into editable fields',()=>{
  const future:ElementData={type:'image',value:'fallback',width:320,height:100,extension:{kind:'yichen.semantic',version:2,children:[{value:'Private'}]}};
  assert.deepEqual(editableObjectFields(future),[]);assert.equal(nearestObjectField(future,{x:0,y:0}),null);
  assert.throws(()=>updateObjectField(future,'fake','replacement'),/未知版本/);
  const current=simple();(semanticOf(current)!.construction as {version:number}).version=2;
  assert.deepEqual(editableObjectFields(current),[]);
  const nested=source([{value:'fallback',extension:{kind:'unknown.module',version:9},valueList:[{value:'Private'}]}]);
  assert.deepEqual(editableObjectFields(nested),[]);
});

test('editable fields get underlines but pure images and empty geometric objects do not get fabricated fields',()=>{
  const element=simple('');assert.match(decodeURIComponent(element.value),/<line [^>]*stroke="#6f8d7e"/);
  const image:ElementData={type:'image',value:'data:image/png;base64,YQ==',width:80,height:60};
  assert.deepEqual(editableObjectFields(source([image])),[]);
  const construction:SemanticConstruction={version:1,width:320,height:150,nodes:[{...createSemanticNode('rect'),x:12,y:12}],rule:{version:1,parts:[]}};
  const geometry=makeSemantic({construction});assert.deepEqual(editableObjectFields(geometry),[]);
  assert.doesNotMatch(constructionSvg(construction),/stroke="#6f8d7e"/);
});

test('ink source stores pen points and typed slots separately, and never claims handwriting recognition',()=>{
  const element=makeInk({id:'ink_one',width:400,height:240,strokes:[{id:'stroke_one',color:'#223344',width:2,points:[{x:10,y:10,pressure:.5},{x:40,y:20,pressure:.7}]}],slots:[slot()]});
  const ink=inkOf(element)!;assert.doesNotThrow(()=>assertInkObject(ink));
  assert.equal(inkText(ink),'Typed text');assert.equal(requiredFixture(requiredFixture(ink.strokes[0]).points[1]).pressure,.7);
  const fields=editableObjectFields(element);assert.equal(fields.length,1);
  const next=updateObjectField(element,requiredFixture(fields[0]).id,'Changed typed text');
  assert.deepEqual(inkOf(next)!.strokes,ink.strokes);assert.equal(inkOf(next)!.fallbackText,'Changed typed text');
  assert.match(inkSvg(ink),/stroke="#6f8d7e"/);
});

test('legacy bitmap ink remains a background with no invented pen strokes or text fields',()=>{
  const element=makeInk({width:320,height:180,background:{kind:'legacy-bitmap',dataUrl:'data:image/png;base64,YQ==',legacyExtension:{kind:'yichen.ink-preview',version:1,opaque:'retained'}}});
  const ink=inkOf(element)!;assert.deepEqual(ink.strokes,[]);assert.deepEqual(ink.slots,[]);
  assert.deepEqual(editableObjectFields(element),[]);assert.equal(inkText(ink),'');
  assert.deepEqual(ink.background?.legacyExtension,{kind:'yichen.ink-preview',version:1,opaque:'retained'});
});

test('ink slot identities survive movement and other slot deletion without retargeting old field IDs',()=>{
  const element=makeInk({width:400,height:240,slots:[slot('first','First'),{...slot('second','Second'),y:100}]});
  const second=editableObjectFields(element)[1];const moved=clone(element),ink=inkOf(moved)!;
  ink.slots.splice(0,1);requiredFixture(ink.slots[0]).x=50;ink.fallbackText=inkText(ink);
  const next=updateObjectField(moved,requiredFixture(second).id,'Still second');assert.equal(requiredFixture(inkOf(next)!.slots[0]).id,'second');assert.equal(requiredFixture(inkOf(next)!.slots[0]).text,'Still second');
});

test('invalid ink geometry, remote bitmap sources, duplicate IDs, and stale output caches are rejected',()=>{
  const element=makeInk({width:400,height:240,slots:[slot()]});
  for(const mutate of [(ink:ReturnType<typeof inkOf>)=>{requiredFixture(ink!.slots[0]).x=-1;},(ink:ReturnType<typeof inkOf>)=>{ink!.background={kind:'legacy-bitmap',dataUrl:'https://example.com/image.png'};},(ink:ReturnType<typeof inkOf>)=>{ink!.slots.push(requiredFixture(clone(ink!.slots[0])));},(ink:ReturnType<typeof inkOf>)=>{ink!.fallbackText='Stale';}]){
    const next=clone(element);mutate(inkOf(next));assert.throws(()=>assertInkObject(inkOf(next)));
  }
});
