import { requiredFixture } from "./test-assertions.js";
import assert from 'node:assert/strict';
import test from 'node:test';
import { clone, type DocumentNote } from '../../src/tools/document-core/contracts.js';
import { cloneDocument, decodeNative, DocumentHistory, encodeNative, newDocument, newLeaf, validateDocument } from '../../src/tools/document-core/document-model.js';
import { anchorState, withoutAnnotationAnchors, isHiddenDocumentElement } from '../../src/tools/document-core/annotation-anchors.js';

function fixture(){
  const doc=newDocument('Notes fixture');
  const now='2026-10-23T00:00:00.000Z';
  doc.content.main=[{value:'Before '},{value:'exact selected words',groupIds:['note-range']},{value:' after'}];
  const leaf=newLeaf('Details','main','leaf-anchor',doc.page);
  leaf.content.main=[{value:'Leaf quote',groupIds:['leaf-range']}];
  doc.leaves.push(leaf);
  doc.notes=[
    {id:'journal',kind:'journal',text:'Working record',createdAt:now,updatedAt:now,flowId:'main'},
    {id:'comment',kind:'comment',text:'Document comment',createdAt:now,updatedAt:now,flowId:'main',resolved:true},
    {id:'annotation',kind:'annotation',text:'A supplement',createdAt:now,updatedAt:now,flowId:'main',anchor:{id:'note-range',quote:'exact selected words'}},
    {id:'leaf-note',kind:'annotation',text:'Leaf supplement',createdAt:now,updatedAt:now,flowId:leaf.id,anchor:{id:'leaf-range',quote:'Leaf quote'}},
  ];
  return doc;
}

test('notes and text bindings round trip; older documents need no migration',()=>{
  const doc=fixture();
  assert.deepEqual(decodeNative(encodeNative(doc)),doc);
  assert.equal(validateDocument(newDocument('Old snapshot')).notes,undefined);
});

test('reopened copies remap note identities, text anchors and leaf references together',()=>{
  const original=fixture(),before=clone(original),copy=cloneDocument(original,'Copy');
  assert.notEqual(requiredFixture(copy.notes![0]).id,requiredFixture(original.notes![0]).id);
  const anchor=requiredFixture(copy.notes![2]).anchor!.id;
  assert.notEqual(anchor,'note-range');
  assert.equal(anchorState(copy.content,anchor),'located');
  assert.equal(requiredFixture(copy.notes![3]).flowId,requiredFixture(copy.leaves[0]).id);
  assert.equal(anchorState(requiredFixture(copy.leaves[0]).content,requiredFixture(copy.notes![3]).anchor!.id),'located');
  assert.deepEqual(original,before);
});

test('deleted target remains a valid orphan note rather than being matched by quote',()=>{
  const doc=fixture();
  doc.content.main=[{value:'exact selected words'}];
  const restored=decodeNative(encodeNative(doc));
  assert.equal(anchorState(restored.content,requiredFixture(restored.notes![2]).anchor!.id),'missing');
  assert.equal(requiredFixture(restored.notes![2]).text,'A supplement');
});

test('hidden stale membership cannot redirect a visible annotation or leak into reading',()=>{
  const doc=fixture();
  const hidden={value:'Hidden stale quote',hide:true,groupIds:['note-range']};
  doc.content.main.unshift(hidden);
  assert.equal(isHiddenDocumentElement(hidden),true);
  assert.equal(anchorState(doc.content,'note-range'),'ambiguous');
  assert.equal(isHiddenDocumentElement({value:'Deleted',trace:[{type:'deleted'}]}),true);
  assert.equal(isHiddenDocumentElement({value:'Opaque trace',trace:{future:true}}),false);
});

test('outer history restores or removes note and anchor in one operation',()=>{
  const initial=newDocument('Atomic annotation'),history=new DocumentHistory(),next=clone(initial);
  history.record(initial);
  next.content=fixture().content;
  next.notes=[requiredFixture(fixture().notes![2])];
  const undone=history.undo(next)!;
  assert.equal(undone.notes,undefined);
  assert.equal(anchorState(undone.content,'note-range'),'missing');
  const redone=history.redo(undone)!;
  assert.equal(redone.notes!.length,1);
  assert.equal(anchorState(redone.content,'note-range'),'located');
});

test('template projection removes only managed note bindings, preserving source and other groups',()=>{
  const doc=fixture();
  requiredFixture(doc.content.main[1]).groupIds=['note-range','external-group'];
  const clean=withoutAnnotationAnchors(doc.content,doc.notes!.flatMap(note=>note.anchor?[note.anchor.id]:[]));
  assert.deepEqual(requiredFixture(clean.main[1]).groupIds,['external-group']);
  assert.deepEqual(requiredFixture(doc.content.main[1]).groupIds,['note-range','external-group']);
});

test('invalid note payloads and unsafe group ids are rejected before persistence',()=>{
  const cases:Array<(d:ReturnType<typeof fixture>)=>void>=[
    d=>{requiredFixture(d.notes![1]).id=requiredFixture(d.notes![0]).id;},
    d=>{requiredFixture(d.notes![2]).flowId='missing-flow';},
    d=>{requiredFixture(d.notes![2]).anchor!.id=requiredFixture(d.notes![3]).anchor!.id;},
    d=>{requiredFixture(d.notes![2]).anchor!.quote='';},
    d=>{delete requiredFixture(d.notes![2]).anchor;},
    d=>{requiredFixture(d.notes![0]).anchor={id:'bad',quote:'bad'};},
    d=>{requiredFixture(d.notes![0]).text=' '.repeat(3);},
    d=>{requiredFixture(d.notes![0]).text='x'.repeat(20001);},
    d=>{requiredFixture(d.notes![0]).createdAt='not-a-date';},
    d=>{requiredFixture(d.notes![0]).resolved='yes' as unknown as boolean;},
    d=>{d.notes=Array.from({length:1001},(_,i)=>({...d.notes![0],id:`note-${i}`} as DocumentNote));},
    d=>{requiredFixture(d.content.main[1]).groupIds=['unsafe id'];},
    d=>{requiredFixture(d.content.main[1]).groupIds=['duplicate','duplicate'];},
  ];
  for(const corrupt of cases){const doc=fixture();corrupt(doc);assert.throws(()=>validateDocument(doc));}
});
