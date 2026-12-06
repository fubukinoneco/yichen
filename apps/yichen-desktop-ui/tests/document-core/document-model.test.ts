import { requiredFixture } from "./test-assertions.js";
import assert from 'node:assert/strict';
import test from 'node:test';
import {clone, defaultPage, emptyFlow, type ElementData, type NotebookDocument, type PageTemplate} from '../../src/tools/document-core/contracts.js';
import {
  cloneDocument, decodeNative, DocumentHistory, encodeNative, getFullSnapshot,
  newDocument, newLeaf, snapshotLimits, SnapshotRevisionError, SnapshotValidationError, validateDocument, validateTemplate,
} from '../../src/tools/document-core/document-model.js';

const encoded = (document: unknown): string => JSON.stringify({format: 'yichen-notebook', version: 1, documentVersion: 1, document});
const invalid = (document: unknown): void => { assert.throws(() => decodeNative(encoded(document)), SnapshotValidationError); };

function fixture(): NotebookDocument {
  const document = newDocument('A complete notebook');
  document.revision = 7;
  document.content.header = [{value: 'Header', id: 'header'}];
  document.content.footer = [{value: 'Footer', extension: {kind: 'future.footer', a: [true, null, {raw: 'retained'}]}}];
  const leaf = newLeaf('First leaf', 'main', 'anchor-one', document.page);
  const nested = newLeaf('Nested leaf', leaf.id, 'anchor-two', document.page);
  document.leaves.push(leaf, nested);
  document.content.main = [
    {value: 'Open first leaf', type: 'hyperlink', id: 'anchor-one', url: `yichen-leaf:${leaf.id}`, extension: {kind: 'yichen.leaf-reference', version: 1, leafId: leaf.id, anchorId: 'anchor-one'}},
    {value: 'Opaque', extension: {kind: 'future.object', version: 91, nested: {id: leaf.id, source: [{type: 'image', value: 'https://not-executed.invalid/raw.png'}]}}},
    {value: '', type: 'table', id: 'table-one', trList: [{id: 'row-one', height: 30, tdList: [{id: 'cell-one', colspan: 1, rowspan: 1, value: [{value: 'Cell', id: 'cell-text', tableId: 'table-one', trId: 'row-one', tdId: 'cell-one'}]}]}]},
    {value: 'Semantic fallback', id: 'semantic-fallback', extension: {kind: 'yichen.semantic', version: 1, objectId: 'semantic-one', title: 'A source', layout: 'stack', labels: ['A'], output: 'vector', fallbackText: 'fallback', children: [{value: 'Child', id: 'semantic-child'}]}},
    {value: 'Symbol fallback', extension: {kind: 'yichen.symbol', version: 1, objectId: 'symbol-one', symbol: 'alpha', definition: 'a in math'}},
  ];
  leaf.content.main = [{value: 'Nested', id: 'anchor-two', type: 'hyperlink', url: `yichen-leaf://${nested.id}`, extension: {kind: 'yichen.leaf-reference', version: 1, leafId: nested.id, anchorId: 'anchor-two'}}];
  nested.content.main = [{value: 'Retained leaf text'}];
  document.templateStamp = {sourceId: 'template_original', name: 'Template at creation', createdAt: new Date().toISOString()};
  return document;
}

test('native snapshot round-trips all flows, leaves, provenance and opaque extension data', () => {
  const document = fixture();
  assert.deepEqual(decodeNative(encodeNative(document)), document);
  const restored = decodeNative(encodeNative(document));
  requiredFixture(restored.content.header[0]).value = 'Changed';
  assert.equal(requiredFixture(document.content.header[0]).value, 'Header');
  assert.equal(JSON.parse(encodeNative(document)).format, 'yichen-notebook');
  assert.equal(JSON.parse(encodeNative(document)).documentVersion, 1);
  assert.equal(JSON.parse(encodeNative(document)).engine, undefined);
});

test('getFullSnapshot is detached, exact-revision and does not commit or increment', () => {
  const document = fixture();
  const before = clone(document);
  const snapshot = getFullSnapshot(document, 7);
  requiredFixture(requiredFixture(snapshot.document.leaves[0]).content.main[0]).value = 'Only snapshot changed';
  assert.deepEqual(document, before);
  assert.equal(snapshot.document.revision, 7);
  assert.throws(() => getFullSnapshot(document, 6), error => error instanceof SnapshotRevisionError && error.code === 'REVISION_MISMATCH');
  assert.throws(() => getFullSnapshot(document, NaN), SnapshotValidationError);
});

test('clone creates independent identities and remaps nested links, anchors and known extensions', () => {
  const source = fixture();
  const before = clone(source);
  const copied = cloneDocument(source, 'A copied notebook');
  assert.notEqual(copied.id, source.id);
  assert.equal(copied.title, 'A copied notebook');
  assert.equal(copied.revision, 0);
  assert.notEqual(requiredFixture(copied.leaves[0]).id, requiredFixture(source.leaves[0]).id);
  assert.equal(requiredFixture(copied.leaves[1]).parentFlowId, requiredFixture(copied.leaves[0]).id);
  const anchor = copied.content.main[0];
  assert.equal(requiredFixture(copied.leaves[0]).anchorElementId, requiredFixture(anchor).id);
  assert.equal(requiredFixture(anchor).url, `yichen-leaf:${requiredFixture(copied.leaves[0]).id}`);
  assert.deepEqual(requiredFixture(anchor).extension, {kind: 'yichen.leaf-reference', version: 1, leafId: requiredFixture(copied.leaves[0]).id, anchorId: requiredFixture(anchor).id});
  assert.equal(requiredFixture(requiredFixture(copied.leaves[0]).content.main[0]).url, `yichen-leaf://${requiredFixture(copied.leaves[1]).id}`);
  assert.equal((requiredFixture(requiredFixture(copied.leaves[0]).content.main[0]).extension as Record<string, unknown>).anchorId, requiredFixture(copied.leaves[1]).anchorElementId);
  const semantic = requiredFixture(copied.content.main[3]).extension as {objectId: string; children: ElementData[]};
  assert.notEqual(semantic.objectId, 'semantic-one');
  assert.notEqual(requiredFixture(semantic.children[0]).id, 'semantic-child');
  assert.notEqual((requiredFixture(copied.content.main[4]).extension as {objectId: string}).objectId, 'symbol-one');
  const table = copied.content.main[2];
  const row = (requiredFixture(table).trList as {id: string; tdList: {id: string; value: ElementData[]}[]}[])[0];
  assert.equal(requiredFixture(requiredFixture(requiredFixture(row).tdList[0]).value[0]).tableId, requiredFixture(table).id);
  assert.equal(requiredFixture(requiredFixture(requiredFixture(row).tdList[0]).value[0]).trId, requiredFixture(row).id);
  assert.equal(requiredFixture(requiredFixture(requiredFixture(row).tdList[0]).value[0]).tdId, requiredFixture(requiredFixture(row).tdList[0]).id);
  assert.deepEqual(requiredFixture(copied.content.main[1]).extension, requiredFixture(source.content.main[1]).extension);
  assert.deepEqual(copied.templateStamp, source.templateStamp);
  requiredFixture(requiredFixture(copied.leaves[1]).content.main[0]).value = 'Independent';
  assert.deepEqual(source, before);
});

test('future recognized extension versions survive reopening and cloning as untouched opaque JSON', () => {
  const document = fixture();
  const futureExtensions = [
    {kind: 'yichen.semantic', version: 2, objectId: 'future-object', title: {schema: 'changed'}, layout: 'future-layout', labels: {raw: ['A']}, output: null, fallbackText: ['raw'], children: [
      {id: 'future-child', type: 'image', value: 'https://not-executed.invalid/raw.svg', extension: {kind: 'yichen.symbol', version: 1, objectId: 'future-nested', symbol: 5, definition: []}},
      {futureRawSource: {ids: [requiredFixture(document.leaves[0]).id, 'anchor-one']}},
    ]},
    {kind: 'yichen.symbol', version: 2, objectId: {futureId: 'symbol-one'}, symbol: {raw: 'alpha'}, definition: ['changed', 'shape']},
    {kind: 'yichen.leaf-reference', version: 2, leafId: requiredFixture(document.leaves[0]).id, anchorId: 'anchor-one', raw: {link: `yichen-leaf:${requiredFixture(document.leaves[0]).id}`}},
  ];
  document.content.main.push(...futureExtensions.map((extension, index) => ({id: `future-outer-${index}`, type: 'image', value: 'data:image/png;base64,iVBORw0KGgo=', extension})));
  const rawExtensions = futureExtensions.map(extension => JSON.stringify(extension));
  const reopened = decodeNative(encodeNative(document));
  const copied = cloneDocument(reopened, 'Future modules copied');
  assert.notEqual(copied.id, document.id);
  for (let index = 0; index < futureExtensions.length; index++) {
    const offset = document.content.main.length - futureExtensions.length + index;
    assert.equal(JSON.stringify(requiredFixture(reopened.content.main[offset]).extension), rawExtensions[index]);
    assert.equal(JSON.stringify(requiredFixture(copied.content.main[offset]).extension), rawExtensions[index]);
    assert.notEqual(requiredFixture(copied.content.main[offset]).id, requiredFixture(document.content.main[offset]).id);
  }
  const outer = reopened.content.main.at(-3)!;
  outer.value = 'https://example.com/active-outer-image.png';
  invalid(reopened);
  outer.type = 'hyperlink'; outer.value = 'Fallback'; outer.url = 'javascript:alert(1)';
  invalid(reopened);
});

test('known version-one extension fields fail closed before UI consumers receive invalid values', () => {
  const source = fixture();
  const semantic = requiredFixture(source.content.main[3]).extension as Record<string, unknown>;
  for (const [key, value] of [
    ['objectId', 4], ['title', []], ['layout', 'unsupported-layout'], ['labels', ['A', null]],
    ['output', {}], ['fallbackText', 3], ['sourceTemplate', false], ['children', {}],
  ] as const) {
    const document = fixture();
    requiredFixture(document.content.main[3]).extension = {...clone(semantic), [key]: value};
    invalid(document);
  }
  for (const key of ['objectId', 'title', 'layout', 'labels', 'output', 'fallbackText', 'children']) {
    const document = fixture();
    const extension = clone(semantic); delete extension[key];
    requiredFixture(document.content.main[3]).extension = extension;
    invalid(document);
  }
  for (const extension of [
    {kind: 'yichen.symbol', version: 1, objectId: 'symbol', symbol: [], definition: ''},
    {kind: 'yichen.symbol', version: 1, objectId: 'symbol', symbol: 'alpha', definition: null},
    {kind: 'yichen.leaf-reference', version: 1, leafId: {}, anchorId: 'anchor'},
    {kind: 'yichen.leaf-reference', version: 1, leafId: 'leaf', anchorId: 0},
  ]) { const document = fixture(); requiredFixture(document.content.main[0]).extension = extension; invalid(document); }
});

test('missing anchors retain leaf content; missing parents and cyclic parents fail closed', () => {
  const document = fixture();
  document.content.main = [{value: 'Anchor was removed'}];
  requiredFixture(document.leaves[0]).content.main = [{value: 'Child anchor was removed too'}];
  const copied = decodeNative(encodeNative(document));
  assert.equal(requiredFixture(requiredFixture(copied.leaves[1]).content.main[0]).value, 'Retained leaf text');
  requiredFixture(document.leaves[0]).parentFlowId = 'missing-parent';
  invalid(document);
  requiredFixture(document.leaves[0]).parentFlowId = requiredFixture(document.leaves[1]).id;
  invalid(document);
});

test('invalid envelope, core shapes, revision and pages fail without a partial document', () => {
  assert.throws(() => decodeNative('{broken'), SnapshotValidationError);
  assert.throws(() => decodeNative('<html>not a snapshot</html>'), SnapshotValidationError);
  const envelope = JSON.parse(encoded(fixture()));
  envelope.version = 2;
  assert.throws(() => decodeNative(JSON.stringify(envelope)), SnapshotValidationError);
  envelope.version = 1; envelope.documentVersion = 2;
  assert.throws(() => decodeNative(JSON.stringify(envelope)), SnapshotValidationError);
  for (const mutate of [
    (document: NotebookDocument) => { document.revision = -1; },
    (document: NotebookDocument) => { document.revision = 1.5; },
    (document: NotebookDocument) => { document.updatedAt = 'yesterday'; },
    (document: NotebookDocument) => { document.page.margins = [150, 10, 150, 10]; },
    (document: NotebookDocument) => { document.content.main = [{value: 4} as unknown as ElementData]; },
    (document: NotebookDocument) => { requiredFixture(document.leaves[1]).id = requiredFixture(document.leaves[0]).id; },
  ]) { const document = fixture(); mutate(document); invalid(document); }
  const document = fixture();
  delete (document.content as unknown as Record<string, unknown>).footer;
  invalid(document);
});

test('embedded raster and safe generated SVG accepted; external and active content rejected', () => {
  const svg = '<svg xmlns="http://www.w3.org/2000/svg" width="80" height="50" viewBox="0 0 80 50"><rect x="1" y="1" width="78" height="48" fill="#ffffff" stroke="#111111"/><text x="5" y="25" font-size="12">A &amp; B</text></svg>';
  const document = newDocument('Media');
  for (const value of ['data:image/png;base64,iVBORw0KGgo=', 'data:image/jpeg;base64,/9j/AA==', 'data:image/webp;base64,UklGRg==', `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`, `data:image/svg+xml;base64,${btoa(svg)}`]) {
    document.content.main = [{value, type: 'image'}];
    assert.deepEqual(decodeNative(encodeNative(document)).content.main, document.content.main);
  }
  for (const value of ['https://example.com/image.png', 'file:///tmp/private.png', 'data:text/html;base64,PHNjcmlwdD4=', 'data:image/svg+xml,%3Csvg%20onload%3D%22alert(1)%22%3E%3C%2Fsvg%3E', ...[
    '<svg><script>alert(1)</script></svg>', '<svg><foreignObject><div>Active</div></foreignObject></svg>',
    '<svg><image href="https://example.com/a.png"/></svg>', '<svg><path fill="url(https://example.com/a.svg)"/></svg>',
    '<!DOCTYPE svg><svg/>', '<svg><rect style="fill:red"/></svg>', '<svg xmlns="http://evil.invalid"/>',
  ].map(value => `data:image/svg+xml,${encodeURIComponent(value)}`)]) {
    document.content.main = [{type: 'image', value}]; invalid(document);
  }
  for (const url of ['https://example.com/a?q=b', 'http://example.com/', 'mailto:person@example.com', 'yichen-leaf:leaf_123', 'yichen-leaf://leaf_123']) {
    document.content.main = [{type: 'hyperlink', value: 'Link', url}]; assert.doesNotThrow(() => decodeNative(encodeNative(document)));
  }
  for (const url of ['javascript:alert(1)', 'data:text/html,<script/>', 'file:///private', 'https://user:secret@example.com/', 'https://example.com/\nattack']) {
    document.content.main = [{type: 'hyperlink', value: 'Link', url}]; invalid(document);
  }
  document.content.main = [{type: 'block', value: '', block: {type: 'iframe', iframeBlock: {srcdoc: '<script/>'}}}]; invalid(document);
  document.content.main = [{value: 'Fallback', extension: {kind: 'yichen.semantic', version: 1, objectId: 'object_1', title: 'Source', layout: 'stack', labels: ['A'], output: 'Fallback', fallbackText: 'Fallback', children: [{type: 'image', value: 'https://example.com/hidden.png'}]}}]; invalid(document);
});

test('passive text control values round-trip and clone nested anchors and private identifiers', () => {
  const document = fixture();
  const control: ElementData = {id: 'control-outer', type: 'control', value: '', controlId: 'control-instance', control: {
    type: 'text', prefix: '[', postfix: ']', preText: 'Before', postText: 'After', placeholder: 'Enter text', minWidth: 80, size: 16, disabled: false, groupId: 'control-group',
    extension: {kind: 'future.control-data', rawId: 'not-remapped'},
    value: [{id: 'control-anchor', type: 'hyperlink', value: '', url: `yichen-leaf:${requiredFixture(document.leaves[0]).id}`, valueList: [{value: 'Open leaf'}], extension: {kind: 'yichen.leaf-reference', version: 1, leafId: requiredFixture(document.leaves[0]).id, anchorId: 'control-anchor'}}],
  }};
  document.content.main.push(control);
  requiredFixture(document.leaves[0]).anchorElementId = 'control-anchor';
  const reopened = decodeNative(encodeNative(document));
  assert.deepEqual(reopened, document);
  const copied = cloneDocument(reopened, 'Copied controls');
  const copiedOuter = copied.content.main.at(-1)!;
  const copiedControl = copiedOuter.control as {groupId: string; extension: unknown; value: ElementData[]};
  const copiedAnchor = copiedControl.value[0];
  assert.notEqual(copiedOuter.id, 'control-outer');
  assert.notEqual(copiedOuter.controlId, 'control-instance');
  assert.notEqual(copiedControl.groupId, 'control-group');
  assert.equal(requiredFixture(copiedAnchor).id, requiredFixture(copied.leaves[0]).anchorElementId);
  assert.equal(requiredFixture(copiedAnchor).url, `yichen-leaf:${requiredFixture(copied.leaves[0]).id}`);
  assert.deepEqual(requiredFixture(copiedAnchor).extension, {kind: 'yichen.leaf-reference', version: 1, leafId: requiredFixture(copied.leaves[0]).id, anchorId: requiredFixture(copiedAnchor).id});
  assert.deepEqual(copiedControl.extension, {kind: 'future.control-data', rawId: 'not-remapped'});
  const nullable = newDocument('Empty text control');
  nullable.content.main = [{type: 'control', value: '', control: {type: 'text', value: null, placeholder: 'Empty'}}];
  assert.deepEqual(decodeNative(encodeNative(nullable)), nullable);
});

test('control values cannot hide external media, active links, blocks or excess elements', () => {
  const unsafeChildren: ElementData[] = [
    {type: 'image', value: 'https://example.com/hidden.png'},
    {type: 'hyperlink', value: '', url: 'javascript:alert(1)', valueList: [{value: 'Hidden link'}]},
    {type: 'block', value: '', block: {type: 'iframe', iframeBlock: {srcdoc: '<script>alert(1)</script>'}}},
    {type: 'control', value: '', control: {type: 'text', value: [{type: 'image', value: 'https://example.com/nested.png'}]}},
  ];
  for (const type of ['control', 'text']) for (const child of unsafeChildren) {
    const document = newDocument('Hidden control input');
    document.content.main = [{type, value: '', control: {type: 'text', value: [child]}}];
    invalid(document);
  }
  const document = newDocument('Too many control children');
  document.content.main = [{type: 'control', value: '', control: {type: 'text', value: Array.from({length: snapshotLimits.elements}, () => ({value: ''}))}}];
  assert.throws(() => decodeNative(encoded(document)), error => error instanceof SnapshotValidationError && /elements/.test(error.message));
});

test('malformed and unsupported control payloads fail closed before engine parsing', () => {
  const malformed = [null, [], {}, {type: 'text'}, {type: 'text', value: ''}, {type: 'text', value: {}}, {type: 'text', value: [null]}, {type: 'text', value: [{value: 5}]},
    ...[
      {type: 'select'}, {type: 'unknown'}, {prefix: {}}, {postfix: []}, {preText: 2}, {postText: false}, {placeholder: {}},
      {disabled: 'false'}, {size: 0}, {minWidth: '80'}, {indentation: 'unknown'}, {rowFlex: []}, {compute: 'other + 1'},
      {cascade: []}, {validation: {}}, {valueSets: []},
    ].map(fields => ({type: 'text', value: [], ...fields}))];
  for (const control of malformed) {
    const document = newDocument('Malformed control');
    document.content.main = [{type: 'control', value: '', control}];
    invalid(document);
  }
  const document = newDocument('Missing control');
  document.content.main = [{type: 'control', value: ''}]; invalid(document);
  document.content.main = [{value: 'Orphan component', controlComponent: 'value'}]; invalid(document);
});

test('table geometry preserves horizontal, vertical and fully covered row merges', () => {
  const tables: ElementData[] = [
    {type: 'table', value: '', colgroup: [{width: 100}, {width: 300}], trList: [
      {height: 30, tdList: [{colspan: 2, rowspan: 1, value: [{value: 'Horizontal merge'}]}]},
      {height: 30, tdList: [{colspan: 1, rowspan: 1, value: []}, {colspan: 1, rowspan: 1, value: [{value: 'Right'}]}]},
    ]},
    {type: 'table', value: '', colgroup: [{width: 100}, {width: 300}], trList: [
      {tdList: [{colspan: 1, rowspan: 2, value: [{value: 'Vertical merge'}]}, {colspan: 1, rowspan: 1, value: [{value: 'Top right'}]}]},
      {tdList: [{colspan: 1, rowspan: 1, value: [{value: 'Bottom right'}]}]},
    ]},
    {type: 'table', value: '', trList: [
      {tdList: [{colspan: 2, rowspan: 2, value: [{value: 'Full merge'}]}]},
      {tdList: []},
    ]},
  ];
  const document = newDocument('Valid merged tables');
  document.content.main = tables;
  assert.deepEqual(decodeNative(encodeNative(document)), document);
  assert.deepEqual(cloneDocument(document, 'Copied merged tables').content, document.content);
});

test('malformed table geometry is rejected before persistence or engine layout', () => {
  const cell = (colspan = 1, rowspan = 1) => ({colspan, rowspan, value: [{value: 'Cell'}]});
  const badTables: ElementData[] = [
    {type: 'table', value: ''},
    {type: 'table', value: '', trList: []},
    {type: 'table', value: '', colgroup: 'invalid', trList: [{tdList: [cell()]}]},
    {type: 'table', value: '', trList: [{tdList: null}]},
    {type: 'table', value: '', colgroup: [{width: 100}], trList: [{height: 30, tdList: [cell(2)]}]},
    {type: 'table', value: '', colgroup: [{width: 100}, {width: 100}], trList: [{tdList: [cell()]}]},
    {type: 'table', value: '', colgroup: [{width: 100}], trList: [{tdList: [cell(1, 2)]}]},
    {type: 'table', value: '', colgroup: [{width: 100}, {width: 100}, {width: 100}], trList: [
      {tdList: [cell(), cell(1, 2), cell()]}, {tdList: [cell(2)]},
    ]},
    ...[0, -1, 1.5].flatMap(span => [
      {type: 'table', value: '', trList: [{tdList: [cell(span)]}]},
      {type: 'table', value: '', trList: [{tdList: [cell(1, span)]}]},
    ]),
    ...[0, -1, '100', 10001].map(width => ({type: 'table', value: '', colgroup: [{width}], trList: [{tdList: [cell()]}]})),
    ...[0, -1, '30', 10001].map(height => ({type: 'table', value: '', trList: [{height, tdList: [cell()]}]})),
    {type: 'table', value: '', colgroup: [{width: 6000}, {width: 6000}], trList: [{tdList: [cell(2)]}]},
    {type: 'table', value: '', colgroup: Array.from({length: 101}, () => ({width: 1})), trList: [{tdList: [cell(101)]}]},
    {type: 'table', value: '', trList: Array.from({length: 501}, () => ({tdList: [cell()]}))},
    {type: 'table', value: '', trList: Array.from({length: 101}, () => ({tdList: [cell(100)]}))},
  ];
  for (const table of badTables) {
    const document = newDocument('Malformed table'); document.content.main = [table]; invalid(document);
  }
  const nonFinite = newDocument('Non-finite table');
  nonFinite.content.main = [{type: 'table', value: '', colgroup: [{width: Infinity}], trList: [{tdList: [cell()]}]}];
  assert.throws(() => validateDocument(nonFinite), SnapshotValidationError);
});

test('templates reject real leaf references in every flow and supported nested container',()=>{
  const reference:ElementData={type:'hyperlink',value:'',url:'yichen-leaf:leaf-target',valueList:[{value:'Leaf'}],extension:{kind:'yichen.leaf-reference',version:1,leafId:'leaf-target',anchorId:'anchor-target'}};
  const semantic=(children:ElementData[]):ElementData=>({value:'Visible fallback',extension:{kind:'yichen.semantic',version:1,objectId:'semantic-source',title:'Source',layout:'stack',labels:['Source'],output:'Visible output',fallbackText:'Visible output',children}});
  const controlled=(children:ElementData[]):ElementData=>({value:'Wrapper',control:{type:'text',value:children}});
  const nested:ElementData[]=[reference,
    {value:'Extension-only reference',extension:reference.extension},
    {value:'URL-only reference',url:'yichen-leaf://leaf-target'},
    controlled([reference]),
    {type:'title',value:'',valueList:[controlled([reference])]},
    {type:'table',value:'',trList:[{tdList:[{colspan:1,rowspan:1,value:[controlled([reference])]}]}]},
    semantic([controlled([reference])]),
  ];
  for(const zone of ['header','main','footer'] as const)for(const element of nested){
    const content=emptyFlow();content[zone]=[clone(element)];
    const template:PageTemplate={id:'template-ref',name:'Reference template',page:defaultPage(),content,createdAt:new Date().toISOString()};
    assert.throws(()=>validateTemplate(template),error=>error instanceof SnapshotValidationError&&/loose-leaf references/.test(error.message));
  }
});

test('template validation preserves opaque extension text and unsupported source payload versions',()=>{
  const raw={kind:'future.module',description:'yichen-leaf:plain-text-only',url:'yichen-leaf:private-data',children:[{type:'hyperlink',value:'Private source',url:'yichen-leaf:private-target'}]};
  const future={kind:'yichen.semantic',version:2,children:[{value:'',control:{type:'text',value:[{value:'Private child',extension:{kind:'yichen.leaf-reference',version:1,leafId:'private-leaf',anchorId:'private-anchor'}}]}}]};
  const template:PageTemplate={id:'template-opaque',name:'Opaque template',page:defaultPage(),content:{header:[],main:[{value:'Public fallback',extension:raw},{value:'Future fallback',extension:future},{value:'Literal text yichen-leaf:not-a-link'}],footer:[]},createdAt:new Date().toISOString()};
  const before=clone(template);
  assert.deepEqual(validateTemplate(template),template);
  assert.deepEqual(template,before);
});

test('opaque data must remain JSON-lossless, including unknown nested source fields', () => {
  const document = newDocument('Opaque');
  requiredFixture(document.content.main[0]).extension = {kind: 'unknown', original: {sourceElements: [{value: 'Preserved', nested: {custom: [1, 2, null]}}]}};
  assert.deepEqual(decodeNative(encodeNative(document)), document);
  for (const extension of [{unsupported: undefined}, {unsupported: NaN}, {unsupported: Infinity}, {unsupported: 1n}, {unsupported: () => 1}, {unsupported: new Date()}]) {
    requiredFixture(document.content.main[0]).extension = extension;
    assert.throws(() => validateDocument(document), SnapshotValidationError);
  }
  const cycle: Record<string, unknown> = {}; cycle.self = cycle;
  requiredFixture(document.content.main[0]).extension = cycle;
  assert.throws(() => validateDocument(document), SnapshotValidationError);
});

test('snapshot resource bounds reject excess bytes, leaves, elements and nesting', () => {
  assert.throws(() => decodeNative(' '.repeat(snapshotLimits.bytes + 1)), SnapshotValidationError);
  const leaves = newDocument('Too many leaves');
  leaves.leaves = Array.from({length: snapshotLimits.leaves + 1}, () => newLeaf('Leaf', 'main', 'missing-but-retained', defaultPage()));
  invalid(leaves);
  const elements = newDocument('Too many elements');
  elements.content.main = Array.from({length: snapshotLimits.elements + 1}, () => ({value: ''}));
  invalid(elements);
  const deep = newDocument('Too deep');
  let nested: unknown = 'value';
  for (let i = 0; i < snapshotLimits.depth + 1; i++) nested = {nested};
  requiredFixture(deep.content.main[0]).extension = nested;
  invalid(deep);
});

test('history groups typing, detaches snapshots, includes leaves and keeps current CAS revision', () => {
  const document = fixture();
  const history = new DocumentHistory();
  history.record(document, 'typing', 0);
  requiredFixture(requiredFixture(document.leaves[1]).content.main[0]).value = 'First edit';
  history.record(document, 'typing', 200);
  requiredFixture(requiredFixture(document.leaves[1]).content.main[0]).value = 'Second edit';
  document.revision = 9;
  const undone = history.undo(document)!;
  assert.equal(requiredFixture(requiredFixture(undone.leaves[1]).content.main[0]).value, 'Retained leaf text');
  assert.equal(undone.revision, 9);
  assert.equal(history.canUndo, false);
  assert.equal(history.canRedo, true);
  const redone = history.redo(undone)!;
  assert.equal(requiredFixture(requiredFixture(redone.leaves[1]).content.main[0]).value, 'Second edit');
  assert.equal(redone.revision, 9);
  history.record(redone, 'another-action', 300);
  assert.equal(history.canRedo, false);
  assert.throws(() => history.record(newDocument('Other document')), /another document/);
  history.clear();
  assert.doesNotThrow(() => history.record(newDocument('Other document')));
});

test('history has a bounded 50-entry undo window and ungrouped actions do not merge', () => {
  const document = newDocument('History');
  const history = new DocumentHistory();
  for (let i = 0; i < 55; i++) { history.record(document); document.content = emptyFlow(); requiredFixture(document.content.main[0]).value = `${i + 1}`; }
  let current = document;
  let count = 0;
  while (history.canUndo) { current = history.undo(current)!; count++; }
  assert.equal(count, 50);
  assert.equal(requiredFixture(current.content.main[0]).value, '5');
});
