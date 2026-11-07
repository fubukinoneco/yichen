import { requiredFixture } from "./test-assertions.js";
import test from 'node:test';
import assert from 'node:assert/strict';
import { anchorState, independentAnchorRuns, withoutAnnotationAnchors } from '../../src/tools/document-core/annotation-anchors.js';
import { type ElementData, type FlowData } from '../../src/tools/document-core/contracts.js';
import { makeSemantic, semanticOf } from '../../src/tools/document-core/objects.js';

const flow = (main: ElementData[]): FlowData => ({ header: [], main, footer: [] });
const text = (value: string, ...groupIds: string[]): ElementData => ({ value, ...(groupIds.length ? { groupIds } : {}) });

test('annotation IDs distinguish repeated quotes and contiguous styled wrapper runs', () => {
  const content = flow([text('Same', 'one'), text(' '), text('Same', 'two'),
    { type: 'title', value: '', valueList: [text('A', 'three'), { ...text('B', 'three'), bold: true }] },
    { type: 'hyperlink', value: '', url: 'https://example.invalid', valueList: [text('C', 'three')] }]);
  assert.equal(anchorState(content, 'one'), 'located');
  assert.equal(anchorState(content, 'two'), 'located');
  assert.equal(anchorState(content, 'three'), 'located');
  assert.equal(anchorState(content, 'absent'), 'missing');
});

test('disjoint fragments and separate cell copies are ambiguous instead of retargeting first fragment', () => {
  assert.equal(anchorState(flow([text('A', 'id'), text(' gap '), text('B', 'id')]), 'id'), 'ambiguous');
  const table = (cells: ElementData[][]): ElementData => ({ type: 'table', value: '',
    trList: [{ tdList: cells.map(value => ({ value })) }] });
  assert.equal(anchorState(flow([table([[text('A', 'id'), text('B', 'id')]])]), 'id'), 'located');
  assert.equal(anchorState(flow([table([[text('A', 'id')], [text('B', 'id')]])]), 'id'), 'ambiguous');
  assert.equal(anchorState(flow([text('Body', 'id'), table([[text('Cell', 'id')]])]), 'id'), 'ambiguous');
});

test('private semantic sources and hidden text cannot act as visible annotation positions', () => {
  const semantic = makeSemantic({ children: [text('Original', 'id')], output: 'Visible image' });
  assert.equal(anchorState(flow([semantic]), 'id'), 'missing');
  assert.equal(anchorState(flow([{ ...text('Hidden', 'id'), hide: true }]), 'id'), 'missing');
  assert.equal(anchorState(flow([{ ...text('Deleted', 'id'), trace: [{ type: 'deleted' }] }]), 'id'), 'missing');
  assert.equal(anchorState(flow([semantic, text('Visible', 'id')]), 'id'), 'located');
});

test('unsupported zones, controls and objects never claim to have a navigable text anchor', () => {
  assert.equal(anchorState({ header: [text('Header', 'id')], main: [], footer: [] }, 'id'), 'ambiguous');
  assert.equal(anchorState(flow([{ type: 'control', value: '', control: { type: 'text', value: [text('Value', 'id')] } }]), 'id'), 'ambiguous');
  assert.equal(anchorState(flow([{ type: 'image', value: 'image', groupIds: ['id'] }]), 'id'), 'ambiguous');
});

test('clipboard stripping visits all recognized containers and known sources without changing opaque payloads', () => {
  const semantic = makeSemantic({ children: [text('Original', 'remove', 'keep')], output: 'Image' });
  const opaque = { kind: 'future.module', version: 3, children: [text('Raw', 'remove')] };
  const source: FlowData = { header: [text('Header', 'remove')], footer: [text('Footer', 'keep')], main: [
    { type: 'hyperlink', value: '', valueList: [text('Link', 'remove')] },
    { type: 'control', value: '', control: { type: 'text', value: [text('Control', 'remove')] } },
    { type: 'table', value: '', trList: [{ tdList: [{ value: [text('Cell', 'remove', 'keep')] }] }] },
    semantic, { value: 'Fallback', extension: opaque },
  ] };
  const original = structuredClone(source);
  const result = withoutAnnotationAnchors(source, ['remove']);
  assert.equal(requiredFixture(result.header[0]).groupIds, undefined);
  assert.equal(requiredFixture((requiredFixture(result.main[0]).valueList as ElementData[])[0]).groupIds, undefined);
  assert.equal(requiredFixture((requiredFixture(result.main[1]).control as { value: ElementData[] }).value[0]).groupIds, undefined);
  assert.deepEqual(requiredFixture(requiredFixture(requiredFixture((requiredFixture(result.main[2]).trList as { tdList: { value: ElementData[] }[] }[])[0]).tdList[0]).value[0]).groupIds, ['keep']);
  assert.deepEqual(requiredFixture(semanticOf(result.main[3])?.children[0]).groupIds, ['keep']);
  assert.deepEqual(requiredFixture(result.main[4]).extension, opaque);
  assert.deepEqual(source, original);
});

test('overlap preparation gives grouped graphemes independent arrays without splitting opaque source data', () => {
  const shared = ['old'];
  const semantic = makeSemantic({ children: [{ value: 'Unrendered source', groupIds: shared }], output: 'Image' });
  const source = flow([{ value: '中文👩‍💻', groupIds: shared }, { value: ' tail', groupIds: shared },
    semantic, { value: 'Fallback', extension: { kind: 'future.module', value: 'AB', groupIds: shared } }]);
  const result = independentAnchorRuns(source);
  assert.deepEqual(result.main.slice(0, 3).map(element => element.value), ['中', '文', '👩‍💻']);
  (requiredFixture(result.main[0]).groupIds as string[]).push('new');
  assert.deepEqual(requiredFixture(result.main[1]).groupIds, ['old']);
  assert.deepEqual(requiredFixture(result.main[3]).groupIds, ['old']);
  assert.deepEqual(requiredFixture(source.main[0]).groupIds, ['old']);
  assert.deepEqual(semanticOf(result.main.at(-2)), semanticOf(semantic));
  assert.deepEqual(result.main.at(-1)?.extension, source.main.at(-1)?.extension);
});
