import { requiredFixture } from "./test-assertions.js";
import assert from 'node:assert/strict';
import test from 'node:test';
import { leafIdFromUrl, makeLeafAnchor } from '../../src/tools/document-core/objects.js';
import { newDocument, newLeaf } from '../../src/tools/document-core/document-model.js';
import { deleteLeafBook, leafAnchorState } from '../../src/tools/document-core/leaf-annotations.js';

test('internal book links parse both canonical and legacy schemes, not ordinary or malformed links',()=>{
  assert.equal(leafIdFromUrl('yichen-leaf:leaf-id'),'leaf-id');
  assert.equal(leafIdFromUrl('yichen-leaf://leaf-id'),'leaf-id');
  assert.equal(leafIdFromUrl('https://example.test/leaf-id'),null);
  assert.equal(leafIdFromUrl('yichen-leaf:///wrong'),null);
  assert.equal(leafIdFromUrl('yichen-leaf:wrong#fragment'),null);
});
test('explicit deletion cleans old internal hyperlink pins but preserves opaque payloads',()=>{
  const doc=newDocument('main'),leaf=newLeaf('book','main','compat',doc.page,{references:[]});doc.leaves.push(leaf);
  const unknown={type:'hyperlink',value:'opaque',url:`yichen-leaf://${leaf.id}`,extension:{kind:'future',version:7,data:'retain'}};
  doc.content.main=[{type:'hyperlink',value:'old pin',url:`yichen-leaf://${leaf.id}`},unknown,{value:'ordinary text'}];
  const next=deleteLeafBook(doc,leaf.id);
  assert.deepEqual(next.content.main,[unknown,{value:'ordinary text'}]);assert.equal(next.leaves.length,0);assert.equal(doc.content.main.length,3);
});
test('restored hyperlink label aliases count as one logical marker, not ambiguous copies',()=>{
  const doc=newDocument('main'),leaf=newLeaf('book','main','pin',doc.page,{references:[{id:'ref',sourceFlowId:'main',anchor:{kind:'marker',elementId:'pin'}}]});doc.leaves.push(leaf);
  const marker=makeLeafAnchor(leaf.id,'pin','book','ref');
  requiredFixture((marker.valueList as Record<string,unknown>[])[0]).id=marker.id;
  requiredFixture((marker.valueList as Record<string,unknown>[])[0]).extension=structuredClone(marker.extension);
  doc.content.main=[marker];assert.equal(leafAnchorState(doc,leaf),'located');
  doc.content.main.push(structuredClone(marker));assert.equal(leafAnchorState(doc,leaf),'ambiguous');
});
