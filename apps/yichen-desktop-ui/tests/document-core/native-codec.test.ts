import { requiredFixture } from "./test-assertions.js";
import assert from 'node:assert/strict';
import test from 'node:test';
import {clone, type NotebookAsset} from '../../src/tools/document-core/contracts.js';
import {
  decodeNative, decodeNativeSnapshot, encodeNative, encodeNativeSnapshot, getFullSnapshot,
  importExperimentalSnapshot, inspectExperimentalSnapshot, nativeNotebookFormat,
} from '../../src/tools/document-core/native-codec.js';
import {DocumentHistory, newDocument, validateDocument} from '../../src/tools/document-core/document-model.js';
import {anchorState} from '../../src/tools/document-core/annotation-anchors.js';
import {deleteDocumentNote, documentNotes, putDocumentNote} from '../../src/tools/document-core/document-notes.js';

test('native format is versioned independently of the rendering engine and rejects lab snapshots', () => {
  const doc = newDocument('Native contract');
  const text = encodeNative(doc), envelope = JSON.parse(text);
  assert.equal(nativeNotebookFormat.extension, '.ycnote');
  assert.deepEqual(Object.keys(envelope), ['format', 'version', 'documentVersion', 'document']);
  assert.equal(envelope.format, 'yichen-notebook');
  assert.equal(envelope.version, 1);
  assert.equal(envelope.documentVersion, 1);
  assert.deepEqual(decodeNative(text), doc);
  const legacy = JSON.stringify({format: 'yichen-notebook-review', version: 2, engine: 'canvas-editor@1.0.5', document: doc, future: {raw: true}});
  assert.throws(() => decodeNative(legacy), /Unsupported native/);
  const report = inspectExperimentalSnapshot(legacy);
  assert.deepEqual(report.document, doc);
  assert.equal(report.original, legacy);
  assert.ok(report.warnings.length);
  const imported = importExperimentalSnapshot(legacy);
  assert.equal(new TextDecoder().decode(Uint8Array.from(atob(imported.assets!.at(-1)!.data), c => c.charCodeAt(0))), legacy);
  assert.notEqual(imported.id, doc.id);
  assert.equal(imported.revision, 0);
  assert.equal(doc.assets, undefined);
});

test('opaque envelope and object payloads round trip without interpretation or silent loss', () => {
  const doc = newDocument('Opaque');
  doc.extensions = {'future.document': {shape: ['raw', null, {script: 'not executable'}]}};
  const raw = {kind: 'yichen.semantic', version: 9, children: [{type: 'block', script: 'never interpreted'}]};
  doc.content.main = [{value: 'Safe fallback', extension: raw}];
  const envelope = {...getFullSnapshot(doc, 0), futureEnvelope: {opaque: ['original', {bytes: 'AA=='}]}};
  const encoded = encodeNativeSnapshot(envelope);
  assert.deepEqual(decodeNativeSnapshot(encoded), envelope);
  assert.deepEqual(requiredFixture(decodeNativeSnapshot(encoded).document.content.main[0]).extension, raw);
  assert.throws(() => decodeNative(encoded), /opaque fields/);
  const futureRoot = {...doc, futureRoot: {original: ['not a new business field']}};
  assert.deepEqual(decodeNative(encodeNative(validateDocument(futureRoot))), futureRoot);
});

test('embedded assets preserve arbitrary bytes, while source paths and inconsistent sizes fail closed', () => {
  const doc = newDocument('Assets');
  const asset: NotebookAsset = {id: 'asset.bin', mediaType: 'application/octet-stream', encoding: 'base64', data: 'AAEC//4=', byteLength: 5, filename: 'original.bin', future: {checksum: 'opaque'}};
  doc.assets = [asset];
  assert.deepEqual(decodeNative(encodeNative(doc)).assets, [asset]);
  for (const change of [
    {byteLength: 6}, {data: 'AAEC//4=\n'}, {data: 'AB==', byteLength: 1},
    {encoding: 'url'}, {filename: '../private.bin'}, {sourcePath: 'I:/private.bin'},
    {url: 'https://example.invalid/source'},
  ]) {
    const bad = clone(doc);
    bad.assets = [{...asset, ...change} as NotebookAsset];
    assert.throws(() => validateDocument(bad));
  }
  assert.throws(() => validateDocument({...doc, assets: [asset, asset]}), /unique/);
});

test('validation never evaluates accessor fields, including array entries', () => {
  const doc = newDocument('Inert JSON');
  let executed = false;
  const extension: unknown[] = [];
  Object.defineProperty(extension, 0, {enumerable: true, get() { executed = true; return 'active'; }});
  requiredFixture(doc.content.main[0]).extension = extension;
  assert.throws(() => validateDocument(doc), /accessor/);
  assert.equal(executed, false);
});

test('transactions make character anchors, notes and source text one history entry', () => {
  const doc = newDocument('Atomic edit'), history = new DocumentHistory();
  const next = history.transact(doc, draft => {
    draft.content.main = [{value: 'Bound', groupIds: ['anchor.atomic']}];
    draft.notes = [{id: 'note.atomic', kind: 'annotation', text: 'Actual supplement', createdAt: doc.updatedAt, updatedAt: doc.updatedAt, flowId: 'main', anchor: {id: 'anchor.atomic', quote: 'Bound'}}];
  });
  assert.equal(history.canUndo, true);
  const undo = history.undo(next)!;
  assert.equal(undo.notes, undefined);
  assert.equal(anchorState(undo.content, 'anchor.atomic'), 'missing');
  const redo = history.redo(undo)!;
  assert.equal(anchorState(redo.content, 'anchor.atomic'), 'located');
  assert.equal(requiredFixture(redo.notes![0]).text, 'Actual supplement');
  const before = clone(redo);
  assert.throws(() => history.transact(redo, draft => { requiredFixture(draft.content.main[0]).value = 'unsafe'; draft.revision++; }), /revision/);
  assert.deepEqual(redo, before);
  assert.equal(history.canUndo, true);
  assert.equal(history.canRedo, false);
});

test('notes API returns detached data and removes only unshared managed bindings', () => {
  const doc = newDocument('Notes');
  doc.content.main = [{value: 'Bound', groupIds: ['note.range', 'foreign.range']}];
  const note = {id: 'note', kind: 'annotation' as const, text: 'Supplement', flowId: 'main', createdAt: doc.updatedAt, updatedAt: doc.updatedAt, anchor: {id: 'note.range', quote: 'Bound'}};
  const added = putDocumentNote(doc, note), notes = documentNotes(added);
  requiredFixture(notes[0]).text = 'Detached';
  assert.equal(requiredFixture(added.notes![0]).text, 'Supplement');
  const removed = deleteDocumentNote(added, 'note');
  assert.deepEqual(removed.notes, []);
  assert.deepEqual(requiredFixture(removed.content.main[0]).groupIds, ['foreign.range']);
  assert.deepEqual(requiredFixture(doc.content.main[0]).groupIds, ['note.range', 'foreign.range']);
});
