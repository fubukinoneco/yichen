import { requiredFixture } from "./test-assertions.js";
import assert from 'node:assert/strict';
import test from 'node:test';
import {clone, emptyFlow, type ElementData, type NotebookDocument, type LeafAnchor, type LeafReferenceLocation, type SurfaceKind} from '../../src/tools/document-core/contracts.js';
import {cloneDocument, decodeNative, DocumentHistory, encodeNative, newDocument, newLeaf, validateDocument} from '../../src/tools/document-core/document-model.js';
import {naturalLanguageProjection, projectionText} from '../../src/tools/document-core/document-projection.js';
import {
  addLeafReference, canvasOf, collectDocumentAnnotationIds, deleteLeafBook, leafAnchorState,
  leafReferences, legacyAnnotationToLeaf, removeLeafReference, surfaceOf,
} from '../../src/tools/document-core/leaf-annotations.js';
import {leafOf, makeLeafAnchor, makeSemantic, semanticOf} from '../../src/tools/document-core/objects.js';

const now = '2026-10-23T00:00:00.000Z';
const location = (id: string, sourceFlowId: string, anchor: LeafAnchor): LeafReferenceLocation => ({id, sourceFlowId, anchor, createdAt: now});
const textAnchor = (id: string, nodeId?: string): LeafAnchor => ({kind: 'text', id, quote: 'Original quote', ...(nodeId ? {nodeId} : {})});
function documentOf(kind: SurfaceKind): NotebookDocument {
  const doc = newDocument('Surface fixture');
  if (kind === 'canvas') {
    doc.kind = kind; doc.canvas = {version: 1, templateId: 'official.infinite-canvas', nodes: []};
  }
  return doc;
}
function marker(leafId: string, anchorId: string, referenceId: string): ElementData {
  const element = makeLeafAnchor(leafId, anchorId, 'Book');
  (element.extension as Record<string, unknown>).referenceId = referenceId;
  return element;
}
function body(kind: SurfaceKind) {
  return newLeaf('Book', 'main', 'compatibility', documentOf('paged').page, {kind, references: []});
}

for (const sourceKind of ['paged', 'canvas'] as const) for (const targetKind of ['paged', 'canvas'] as const) {
  test(`${sourceKind} surfaces reference ${targetKind} books without mixing physical content`, () => {
    const doc = documentOf(sourceKind), leaf = body(targetKind), element = marker(leaf.id, 'marker', 'reference');
    leaf.references = [location('reference', 'main', {kind: 'marker', elementId: 'marker', ...(sourceKind === 'canvas' ? {nodeId: 'pin'} : {})})];
    if (sourceKind === 'canvas') doc.canvas!.nodes.push({id: 'pin', x: 20, y: 30, width: 120, height: 40, content: element});
    else doc.content.main = [element];
    if (targetKind === 'canvas') leaf.canvas!.nodes.push({id: 'body', x: 100, y: 100, width: 220, height: 100, content: {value: 'Book text'}});
    else leaf.content.main = [{value: 'Book text'}, {type: 'pageBreak', value: '\n'}, {value: 'Second physical page'}];
    doc.leaves.push(leaf);
    assert.deepEqual(decodeNative(encodeNative(doc)), doc);
    assert.equal(leafAnchorState(doc, leaf), 'located');
    assert.equal(surfaceOf(doc, leaf.id), leaf);
    assert.equal(canvasOf(doc, leaf.id), leaf.canvas);
    assert.match(projectionText(doc, leaf.id), /Book text/);
    assert.doesNotMatch(projectionText(doc), /Book text/);
  });
}

test('recursive relationships are flat shared references, including self-links and back-links', () => {
  const doc = documentOf('paged'), a = body('paged'), b = body('canvas');
  doc.leaves.push(a, b); doc.content.main = [{value: 'Original quote', groupIds: ['root-group']}];
  a.content.main = [marker(b.id, 'a-pin', 'b-from-a'), marker(a.id, 'self-pin', 'a-self')];
  b.canvas!.nodes.push({id: 'canvas-object', x: 10, y: 10, width: 100, height: 80, content: {value: 'Object'}});
  a.references = [location('a-from-main', 'main', textAnchor('root-group')),
    location('a-from-b', b.id, {kind: 'object', elementId: 'canvas-object', nodeId: 'canvas-object'}),
    location('a-self', a.id, {kind: 'marker', elementId: 'self-pin'})];
  b.references = [location('b-from-a', a.id, {kind: 'marker', elementId: 'a-pin'})];
  const reopened = decodeNative(encodeNative(doc)), projection = naturalLanguageProjection(reopened);
  assert.equal(projection.surfaces.length, 3);
  assert.equal(projection.surfaces.filter(surface => surface.id === a.id).length, 1);
  assert.equal(projection.surfaces.find(surface => surface.id === a.id)!.references!.length, 3);
  assert.equal(projection.surfaces.find(surface => surface.id === b.id)!.kind, 'canvas');
  for (const leaf of reopened.leaves) for (const reference of leafReferences(leaf)) assert.equal(leafAnchorState(reopened, leaf, reference), 'located');
  const before = clone(doc), removed = removeLeafReference(doc, a.id, 'a-from-main');
  assert.equal(removed.leaves.length, 2);
  assert.equal(leafReferences(requiredFixture(removed.leaves[0])).length, 2);
  assert.deepEqual(doc, before);
});

test('removing every reference preserves the independent book and adding a new location reuses it', () => {
  const doc = documentOf('paged'), leaf = body('paged');
  leaf.content.main = [{value: 'Retained book text'}];
  leaf.references = [location('first', 'main', textAnchor('group'))];
  doc.leaves.push(leaf); doc.content.main = [{value: 'Original quote', groupIds: ['group']}];
  const orphan = removeLeafReference(doc, leaf.id, 'first');
  assert.deepEqual(leafReferences(requiredFixture(orphan.leaves[0])), []);
  assert.equal(requiredFixture(requiredFixture(orphan.leaves[0]).content.main[0]).value, 'Retained book text');
  assert.equal(leafAnchorState(orphan, requiredFixture(orphan.leaves[0])), 'missing');
  const attached = addLeafReference(orphan, leaf.id, location('second', 'main', textAnchor('group')));
  assert.equal(attached.leaves.length, 1);
  assert.equal(leafAnchorState(attached, requiredFixture(attached.leaves[0])), 'located');
  assert.deepEqual(attached.content, doc.content);
  assert.equal(attached.revision, doc.revision);
  assert.throws(() => removeLeafReference(attached, leaf.id, 'unknown'), /does not exist/);
});

test('text bindings follow real groups, never repeated quotes or physical line numbers', () => {
  const doc = documentOf('paged'), leaf = body('paged');
  leaf.references = [location('text', 'main', textAnchor('range'))]; doc.leaves.push(leaf);
  doc.content.main = [{value: 'Original quote', groupIds: ['range']}];
  assert.equal(leafAnchorState(doc, leaf), 'located');
  doc.content.main.unshift({type: 'pageBreak', value: '\n'}, {value: 'Inserted before the quote'});
  assert.equal(leafAnchorState(doc, leaf), 'located');
  doc.content.main = [{value: 'Original quote'}];
  assert.equal(leafAnchorState(doc, leaf), 'missing');
  assert.equal(decodeNative(encodeNative(doc)).leaves.length, 1);
  doc.content.main = [{value: 'A', groupIds: ['range']}, {value: 'gap'}, {value: 'B', groupIds: ['range']}];
  assert.equal(leafAnchorState(doc, leaf), 'ambiguous');
});

test('canvas text, object and marker locations use stable node identities and detect duplicates', () => {
  const doc = documentOf('canvas'), leaf = body('paged'); doc.leaves.push(leaf);
  doc.canvas!.nodes = [
    {id: 'text-node', x: 40, y: 50, width: 200, height: 80, content: {type: 'area', value: '', valueList: [{value: 'Original quote', groupIds: ['range']}]}},
    {id: 'pin-node', x: 20, y: 30, width: 120, height: 40, content: marker(leaf.id, 'pin-element', 'pin-reference')},
  ];
  leaf.references = [location('text-reference', 'main', textAnchor('range', 'text-node')),
    location('object-reference', 'main', {kind: 'object', elementId: 'text-node', nodeId: 'text-node'}),
    location('pin-reference', 'main', {kind: 'marker', elementId: 'pin-element', nodeId: 'pin-node'})];
  for (const reference of leaf.references) assert.equal(leafAnchorState(doc, leaf, reference), 'located');
  requiredFixture(doc.canvas!.nodes[0]).x = 900;
  assert.equal(leafAnchorState(doc, leaf), 'located');
  const copy = clone(doc.canvas!.nodes[0]); requiredFixture(copy).id = 'duplicate-node'; doc.canvas!.nodes.push(requiredFixture(copy));
  const broad = location('broad', 'main', textAnchor('range'));
  assert.equal(leafAnchorState(doc, leaf, broad), 'ambiguous');
  assert.equal(leafAnchorState(doc, leaf), 'located');
  requiredFixture(doc.canvas!.nodes[1]).content = {value: 'A different object', id: 'pin-element'};
  assert.equal(leafAnchorState(doc, leaf, leaf.references[2]), 'missing');
  doc.canvas!.nodes = [];
  for (const reference of leaf.references) assert.equal(leafAnchorState(doc, leaf, reference), 'missing');
});

test('object and marker duplicate identities are not silently resolved to the first occurrence', () => {
  const doc = documentOf('paged'), leaf = body('paged'); doc.leaves.push(leaf);
  leaf.references = [location('reference', 'main', {kind: 'marker', elementId: 'marker'})];
  doc.content.main = [marker(leaf.id, 'marker', 'reference')];
  assert.equal(leafAnchorState(doc, leaf), 'located');
  doc.content.main.push({...marker(leaf.id, 'marker', 'reference'), hide: true});
  assert.equal(leafAnchorState(doc, leaf), 'ambiguous');
  requiredFixture(leaf.references[0]).anchor = {kind: 'object', elementId: 'marker'};
  assert.equal(leafAnchorState(doc, leaf), 'ambiguous');
});

test('surface validation rejects missing sources and mixed bodies but allows explicit unreferenced books', () => {
  const valid = documentOf('canvas'), paged = body('paged'), canvas = body('canvas'); valid.leaves.push(paged, canvas);
  canvas.references = [location('reference', paged.id, textAnchor('missing-but-retained'))];
  assert.equal(validateDocument(valid).leaves.length, 2);
  for (const mutate of [
    (doc: NotebookDocument) => {requiredFixture(requiredFixture(doc.leaves[1]).references![0]).sourceFlowId = 'missing';},
    (doc: NotebookDocument) => {requiredFixture(doc.leaves[0]).canvas = clone(requiredFixture(doc.leaves[1]).canvas!);},
    (doc: NotebookDocument) => {requiredFixture(doc.leaves[1]).content.main = [{value: 'Physical body is not a canvas'}];},
    (doc: NotebookDocument) => {requiredFixture(doc.leaves[1]).pageUnit = {version: 1, name: 'Forbidden', pages: [emptyFlow()]};},
    (doc: NotebookDocument) => {requiredFixture(doc.leaves[0]).references = clone(requiredFixture(doc.leaves[1]).references!);},
  ]) {const bad = clone(valid); mutate(bad); assert.throws(() => validateDocument(bad));}
  requiredFixture(valid.leaves[0]).parentFlowId = 'stale-compatibility-parent';
  assert.equal(validateDocument(valid).leaves.length, 2);
  delete requiredFixture(valid.leaves[0]).references;
  assert.throws(() => validateDocument(valid), /parent flow does not exist/);
});

test('cloning renews graph, marker, group and canvas identities while preserving opaque payloads and page units', () => {
  const doc = documentOf('paged'), a = body('canvas'), b = body('paged'); doc.leaves.push(a, b);
  a.references = [location('a-text', 'main', textAnchor('root-group')),
    location('a-marker', 'main', {kind: 'marker', elementId: 'root-pin'}),
    location('a-back', b.id, {kind: 'object', elementId: 'body-object'})];
  b.references = [location('b-text', a.id, textAnchor('canvas-group', 'canvas-text')),
    location('b-marker', a.id, {kind: 'marker', elementId: 'canvas-pin-element', nodeId: 'canvas-pin'})];
  const opaque = {kind: 'future.module', version: 2, leafId: a.id, nodeId: 'canvas-text', groupIds: ['root-group'], children: [marker(a.id, 'raw', 'raw')]};
  doc.content.main = [{value: 'Original quote', groupIds: ['root-group']}, marker(a.id, 'root-pin', 'a-marker'), {value: 'Opaque fallback', extension: opaque}];
  a.canvas!.nodes = [
    {id: 'canvas-text', x: 20, y: 30, width: 240, height: 100, content: {type: 'area', value: '', valueList: [{id: 'canvas-run', value: 'Original quote', groupIds: ['canvas-group']}]}},
    {id: 'canvas-pin', x: 20, y: 160, width: 120, height: 40, content: marker(b.id, 'canvas-pin-element', 'b-marker')},
  ];
  b.content.main = [{id: 'body-object', value: 'Retained object'}];
  doc.pageUnit = {version: 1, name: 'Frozen master', pages: [emptyFlow()]};
  b.pageUnit = clone(doc.pageUnit);
  const before = clone(doc), copied = cloneDocument(doc, 'Copied');
  for (const leaf of copied.leaves) for (const reference of leafReferences(leaf)) assert.equal(leafAnchorState(copied, leaf, reference), 'located');
  assert.notEqual(requiredFixture(copied.leaves[0]).id, a.id);
  assert.notEqual(requiredFixture(requiredFixture(copied.leaves[0]).references![0]).id, 'a-text');
  assert.notEqual(requiredFixture(requiredFixture(copied.leaves[0]).references![0]).anchor, requiredFixture(a.references[0]).anchor);
  assert.notEqual(requiredFixture(requiredFixture(copied.leaves[0]).canvas!.nodes[0]).id, 'canvas-text');
  assert.notEqual(requiredFixture((requiredFixture(requiredFixture(copied.leaves[0]).canvas!.nodes[0]).content.valueList as ElementData[])[0]).id, 'canvas-run');
  assert.equal((leafOf(copied.content.main[1]) as unknown as {referenceId: string}).referenceId, requiredFixture(requiredFixture(copied.leaves[0]).references![1]).id);
  assert.deepEqual(requiredFixture(copied.content.main[2]).extension, opaque);
  assert.deepEqual(copied.pageUnit, doc.pageUnit); assert.deepEqual(requiredFixture(copied.leaves[1]).pageUnit, b.pageUnit);
  assert.deepEqual(decodeNative(encodeNative(copied)), copied);
  requiredFixture(requiredFixture(copied.leaves[0]).canvas!.nodes[0]).x = 999;
  assert.deepEqual(doc, before);
});

for (const kind of ['paged', 'canvas'] as const) test(`legacy annotations convert explicitly into editable ${kind} books in one transaction`, () => {
  const doc = documentOf('paged'), text = 'Original annotation\nwith an exact trailing space ';
  doc.content.main = [{value: 'Original quote', groupIds: ['legacy-range', 'external']}];
  doc.notes = [{id: 'old-note', kind: 'annotation', text, flowId: 'main', anchor: {id: 'legacy-range', quote: 'Original quote'}, createdAt: now, updatedAt: now, resolved: true}];
  const before = clone(doc), reopened = decodeNative(encodeNative(doc));
  assert.equal(reopened.leaves.length, 0); assert.equal(reopened.notes!.length, 1);
  const history = new DocumentHistory(); history.record(doc);
  const converted = legacyAnnotationToLeaf(doc, 'old-note', kind), leaf = converted.leaves[0];
  assert.equal(converted.notes!.length, 0); assert.equal(requiredFixture(leaf).kind, kind);
  assert.equal(projectionText(converted, requiredFixture(leaf).id), text);
  assert.deepEqual(requiredFixture(requiredFixture(leaf).references![0]).anchor, textAnchor('legacy-range'));
  assert.equal(requiredFixture(leaf).createdAt, now); assert.equal(requiredFixture(leaf).updatedAt, now); assert.equal(requiredFixture(leaf).resolved, true);
  assert.equal(leafAnchorState(converted, requiredFixture(leaf)), 'located');
  assert.deepEqual(collectDocumentAnnotationIds(converted), ['legacy-range']);
  assert.deepEqual(requiredFixture(converted.content.main[0]).groupIds, ['legacy-range', 'external']);
  assert.deepEqual(history.undo(converted), before);
  assert.deepEqual(history.redo(before)!.leaves, converted.leaves);
  assert.deepEqual(doc, before);
});

test('deleting a book removes no other books, preserves ordinary text and only clears abandoned bindings', () => {
  const doc = documentOf('paged'), a = body('paged'), b = body('canvas');
  const legacy = newLeaf('Legacy dependent', a.id, 'legacy-anchor', doc.page);
  const legacyNested = newLeaf('Legacy nested', legacy.id, 'nested-anchor', doc.page);
  doc.leaves.push(a, b, legacy, legacyNested);
  a.references = [location('a-text', 'main', textAnchor('abandoned')), location('a-preserved', 'main', textAnchor('legacy-note-range')),
    location('a-pin', b.id, {kind: 'marker', elementId: 'pin', nodeId: 'pin-node'})];
  b.references = [location('b-text', 'main', textAnchor('shared')), location('b-from-a', a.id, {kind: 'object', elementId: 'a-body'})];
  a.content.main = [{id: 'a-body', value: 'Deleted body'}];
  const opaque = {kind: 'future.module', version: 3, children: [marker(a.id, 'private-pin', 'private-ref')]};
  const semantic = makeSemantic({children: [marker(a.id, 'semantic-pin', 'semantic-ref')]});
  doc.content.main = [{value: 'All ordinary annotation source text stays', groupIds: ['abandoned', 'shared', 'legacy-note-range', 'external']},
    marker(a.id, 'main-a-pin', 'a-marker'), {value: 'Opaque source', extension: opaque}, semantic];
  b.canvas!.nodes = [{id: 'pin-node', x: 10, y: 20, width: 120, height: 40, content: marker(a.id, 'pin', 'a-pin')},
    {id: 'retained-node', x: 10, y: 100, width: 200, height: 80, content: {value: 'B content'}}];
  doc.notes = [{id: 'inside-a', kind: 'journal', text: 'Owned by A', flowId: a.id, createdAt: now, updatedAt: now},
    {id: 'main-note', kind: 'annotation', text: 'Remaining legacy note', flowId: 'main', anchor: {id: 'legacy-note-range', quote: 'Original quote'}, createdAt: now, updatedAt: now}];
  const before = clone(doc), result = deleteLeafBook(doc, a.id);
  assert.deepEqual(result.leaves.map(leaf => leaf.id), [b.id, legacy.id, legacyNested.id]);
  assert.equal(requiredFixture(result.leaves[0]).canvas!.nodes.length, 1);
  assert.equal(requiredFixture(requiredFixture(result.leaves[0]).canvas!.nodes[0]).content.value, 'B content');
  assert.equal(requiredFixture(result.leaves[0]).references!.length, 1);
  assert.deepEqual(requiredFixture(result.leaves[1]).references, []);
  assert.equal(requiredFixture(requiredFixture(result.leaves[2]).references![0]).sourceFlowId, legacy.id);
  assert.equal(result.notes!.length, 1);
  assert.equal(requiredFixture(result.content.main[0]).value, requiredFixture(before.content.main[0]).value);
  assert.deepEqual(requiredFixture(result.content.main[0]).groupIds, ['shared', 'legacy-note-range', 'external']);
  assert.equal(result.content.main.some(element => leafOf(element)?.leafId === a.id), false);
  assert.deepEqual(requiredFixture(result.content.main[1]).extension, opaque);
  const retainedSource = semanticOf(result.content.main[2])!.children;
  assert.equal(retainedSource.length, 1); assert.equal(leafOf(retainedSource[0]), null);
  assert.equal(semanticOf(result.content.main[2])!.output, semanticOf(semantic)!.output);
  assert.deepEqual(decodeNative(encodeNative(result)), result);
  assert.deepEqual(doc, before);
});

test('deleting one side of a mutual reference does not cascade and remains undoable', () => {
  const doc = documentOf('paged'), a = body('paged'), b = body('paged'); doc.leaves.push(a, b);
  a.references = [location('a-from-b', b.id, {kind: 'marker', elementId: 'b-pin'})];
  b.references = [location('b-from-a', a.id, {kind: 'marker', elementId: 'a-pin'})];
  a.content.main = [marker(b.id, 'a-pin', 'b-from-a')];
  b.content.main = [marker(a.id, 'b-pin', 'a-from-b'), {value: 'Surviving B text'}];
  const history = new DocumentHistory(); history.record(doc);
  const deleted = deleteLeafBook(doc, a.id);
  assert.equal(deleted.leaves.length, 1); assert.equal(requiredFixture(deleted.leaves[0]).id, b.id);
  assert.deepEqual(leafReferences(requiredFixture(deleted.leaves[0])), []);
  assert.equal(requiredFixture(requiredFixture(deleted.leaves[0]).content.main[0]).value, 'Surviving B text');
  assert.deepEqual(history.undo(deleted), doc);
  assert.deepEqual(history.redo(doc), deleted);
});
