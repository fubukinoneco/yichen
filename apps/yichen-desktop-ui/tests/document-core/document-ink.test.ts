import { requiredFixture } from "./test-assertions.js";
import assert from 'node:assert/strict';
import test from 'node:test';
import {clone, type ElementData} from '../../src/tools/document-core/contracts.js';
import {cloneDocument, decodeNative, encodeNative, newDocument, SnapshotValidationError, validateDocument} from '../../src/tools/document-core/document-model.js';
import {inkOf, makeInk, type InkObject} from '../../src/tools/document-core/ink-object.js';

test('generated ink SVG preserves typed whitespace and embedded legacy raster without active references', () => {
  const original = fixture();
  const ink = inkOf(original.content.main[0])!;
  const generated = makeInk({...ink, id: ink.objectId});
  original.content.main = [generated];
  assert.deepEqual(decodeNative(encodeNative(original)), original);
  generated.value = 'data:image/svg+xml,' + encodeURIComponent('<svg><image href="data:image/svg+xml,%3Csvg%2F%3E"/></svg>');
  assert.throws(() => validateDocument(original), /embedded raster/);
});

function fixture() {
  const doc = newDocument('Ink boundary');
  const extension: InkObject = {
    kind: 'yichen.ink', version: 1, objectId: 'ink-original', width: 300, height: 180,
    strokes: [{id: 'stroke-original', color: '#112233', width: 3, points: [{x: 10, y: 20, pressure: .5}]}],
    slots: [{id: 'slot-original', label: 'Source', text: 'Bound text', x: 20, y: 40, width: 150, height: 60, fontSize: 16, color: '#223344'}],
    fallbackText: 'Bound text',
    background: {kind: 'legacy-bitmap', dataUrl: 'data:image/png;base64,iVBORw0KGgo=', legacyExtension: {kind: 'future.source', id: 'opaque-id'}},
  };
  doc.content.main = [{id: extension.objectId, type: 'image', value: 'data:image/png;base64,iVBORw0KGgo=', extension}];
  return doc;
}

test('known ink payloads validate and clone independent object, stroke and slot identities', () => {
  const doc = fixture(), before = clone(doc), restored = decodeNative(encodeNative(doc));
  assert.deepEqual(restored, doc);
  const copied = cloneDocument(doc, 'Copy'), ink = inkOf(copied.content.main[0])!;
  assert.notEqual(ink.objectId, 'ink-original');
  assert.equal(ink.objectId, requiredFixture(copied.content.main[0]).id);
  assert.notEqual(requiredFixture(ink.strokes[0]).id, 'stroke-original');
  assert.notEqual(requiredFixture(ink.slots[0]).id, 'slot-original');
  assert.deepEqual(ink.background, inkOf(doc.content.main[0])!.background);
  requiredFixture(copied.content.main[0]).value = 'data:image/png;base64,AAAA';
  assert.deepEqual(doc, before);
});

test('known ink source geometry, output and bitmap URLs fail closed before persistence', () => {
  for (const mutate of [
    (ink: InkObject) => {ink.fallbackText = 'Stale cache';},
    (ink: InkObject) => {ink.width = 0;},
    (ink: InkObject) => {requiredFixture(requiredFixture(ink.strokes[0]).points[0]).pressure = 2;},
    (ink: InkObject) => {requiredFixture(ink.slots[0]).width = 1000;},
    (ink: InkObject) => {ink.background!.dataUrl = 'https://example.invalid/remote.png';},
    (ink: InkObject) => {ink.background!.dataUrl = 'data:image/png;base64,iVBORw0KGgo=\n';},
  ]) {
    const doc = fixture(); mutate(inkOf(doc.content.main[0])!);
    assert.throws(() => validateDocument(doc), SnapshotValidationError);
  }
});

test('future ink versions remain opaque while their active image fallback stays guarded', () => {
  const doc = fixture(), opaque = {kind: 'yichen.ink', version: 2, objectId: {future: true}, slots: 'future-shape', privateSource: [{id: 'not-remapped'}]};
  requiredFixture(doc.content.main[0]).extension = opaque;
  assert.deepEqual(requiredFixture(decodeNative(encodeNative(doc)).content.main[0]).extension, opaque);
  assert.deepEqual(requiredFixture(cloneDocument(doc, 'Future copy').content.main[0]).extension, opaque);
  doc.content.main[0] = {...doc.content.main[0], value: 'https://example.invalid/remote.png'} as ElementData;
  assert.throws(() => validateDocument(doc), SnapshotValidationError);
});
