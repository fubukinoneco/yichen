import { requiredFixture } from "./test-assertions.js";
import assert from 'node:assert/strict';
import test from 'node:test';
import { canvasAnchorRange, canvasText, bindCanvasText, changeCanvasText } from '../../src/tools/document-core/canvas-text.js';
import { newDocument, newLeaf, validateDocument } from '../../src/tools/document-core/document-model.js';
import { leafAnchorState, leafReferences } from '../../src/tools/document-core/leaf-annotations.js';
import { makeLeafAnchor } from '../../src/tools/document-core/objects.js';
import { unlinkLeafLocation } from '../../src/tools/document-core/leaf-reference-edit.js';

test('canvas insertions use actual input ranges, retaining styled anchored characters',()=>{
  const source=bindCanvasText({id:'text',value:'alpha beta',bold:true},6,10,'bound');
  const prefixed=changeCanvasText(source,'new alpha beta',{start:0,end:0,inputType:'insertText',before:'alpha beta'});
  assert.deepEqual(canvasAnchorRange(prefixed,'bound'),{start:10,end:14});
  assert.equal(prefixed.id,'text');assert.equal(requiredFixture((prefixed.valueList as {bold:boolean}[])[0]).bold,true);
  const inside=changeCanvasText(prefixed,'new alpha beXta',{start:12,end:12,inputType:'insertText',before:'new alpha beta'});
  assert.deepEqual(canvasAnchorRange(inside,'bound'),{start:10,end:15});
});
test('repeated identical text does not move a deleted anchor onto another occurrence',()=>{
  const first=bindCanvasText({value:'aaa'},0,1,'first');
  const next=changeCanvasText(first,'aa',{start:0,end:1,inputType:'deleteContentForward',before:'aaa'});
  assert.equal(canvasAnchorRange(next,'first'),null);
  const last=bindCanvasText({value:'aaa'},2,3,'last');
  assert.deepEqual(canvasAnchorRange(changeCanvasText(last,'aa',{start:0,end:1,inputType:'deleteContentForward',before:'aaa'}),'last'),{start:1,end:2});
});
test('canvas UTF16 browser selection and backwards deletion preserve the intended text only',()=>{
  const source=bindCanvasText({value:'A😀中文'},3,5,'bound');
  const next=changeCanvasText(source,'A中文',{start:3,end:3,inputType:'deleteContentBackward',before:'A😀中文'});
  assert.equal(canvasText(next),'A中文');assert.deepEqual(canvasAnchorRange(next,'bound'),{start:1,end:3});
});
test('whole replacement and unavailable input ranges never guess anchor positions',()=>{
  const source=bindCanvasText({value:'same same'},0,4,'bound');
  assert.equal(canvasAnchorRange(changeCanvasText(source,'same',{start:0,end:9,inputType:'insertFromPaste',before:'same same'}),'bound'),null);
  assert.equal(canvasAnchorRange(changeCanvasText(source,'same'),'bound'),null);
  assert.equal(canvasAnchorRange(changeCanvasText(source,'same',{start:0,end:1,inputType:'insertText',before:'different'}),'bound'),null);
});
test('unlinking a last real pin preserves the independent book and removes only that marker',()=>{
  const doc=newDocument('main'),leaf=newLeaf('book','main','pin',doc.page,{references:[{id:'ref',sourceFlowId:'main',anchor:{kind:'marker',elementId:'pin'}}]});
  leaf.content.main=[{value:'saved body'}];doc.leaves.push(leaf);doc.content.main=[{value:'before'},makeLeafAnchor(leaf.id,'pin','book','ref'),{value:'after'}];
  const next=unlinkLeafLocation(doc,leaf.id,'ref');
  assert.equal(next.leaves.length,1);assert.deepEqual(requiredFixture(next.leaves[0]).content,leaf.content);assert.deepEqual(leafReferences(requiredFixture(next.leaves[0])),[]);
  assert.deepEqual(next.content.main,[{value:'before'},{value:'after'}]);assert.equal(doc.content.main.length,3);validateDocument(next);
});
test('ambiguous duplicate marker ids never delete another books pin',()=>{
  const doc=newDocument('main'),a=newLeaf('A','main','same',doc.page,{references:[{id:'a-ref',sourceFlowId:'main',anchor:{kind:'marker',elementId:'same'}}]}),b=newLeaf('B','main','same',doc.page,{references:[{id:'b-ref',sourceFlowId:'main',anchor:{kind:'marker',elementId:'same'}}]});
  doc.leaves.push(a,b);doc.content.main=[makeLeafAnchor(a.id,'same','A','a-ref'),makeLeafAnchor(b.id,'same','B','b-ref')];
  assert.equal(leafAnchorState(doc,a),'ambiguous');const next=unlinkLeafLocation(doc,a.id,'a-ref');
  assert.equal(next.content.main.length,2);assert.equal(leafReferences(requiredFixture(next.leaves[1])).length,1);assert.deepEqual(leafReferences(requiredFixture(next.leaves[0])),[]);
});
test('canvas pins are scoped to their node identity even with duplicate child ids',()=>{
  const doc=newDocument('main');doc.kind='canvas';doc.canvas={version:1,templateId:'official.infinite-canvas',nodes:[]};
  const a=newLeaf('A','main','same',doc.page,{references:[{id:'a-ref',sourceFlowId:'main',anchor:{kind:'marker',elementId:'same',nodeId:'node-a'}}]}),b=newLeaf('B','main','same',doc.page,{references:[{id:'b-ref',sourceFlowId:'main',anchor:{kind:'marker',elementId:'same',nodeId:'node-b'}}]});doc.leaves.push(a,b);
  doc.canvas.nodes=[{id:'node-a',x:0,y:0,width:100,height:60,content:makeLeafAnchor(a.id,'same','A','a-ref')},{id:'node-b',x:10,y:10,width:100,height:60,content:makeLeafAnchor(b.id,'same','B','b-ref')}];
  const next=unlinkLeafLocation(doc,a.id,'a-ref');assert.equal(next.canvas!.nodes.length,1);assert.equal(requiredFixture(next.canvas!.nodes[0]).id,'node-b');assert.equal(leafAnchorState(next,requiredFixture(next.leaves[1])),'located');
});
test('shared text anchor remains until its last location is detached',()=>{
  const doc=newDocument('main');const reference=(id:string)=>({id,sourceFlowId:'main',anchor:{kind:'text' as const,id:'bound',quote:'Text'}});
  const leaf=newLeaf('A','main','bound',doc.page,{references:[reference('first'),reference('second')]});doc.leaves.push(leaf);doc.content.main=[{value:'Text',groupIds:['bound']}];
  const first=unlinkLeafLocation(doc,leaf.id,'first');assert.equal(leafAnchorState(first,requiredFixture(first.leaves[0])),'located');
  const last=unlinkLeafLocation(first,leaf.id,'second');assert.deepEqual(last.content.main,[{value:'Text'}]);assert.equal(last.leaves.length,1);validateDocument(last);
});
