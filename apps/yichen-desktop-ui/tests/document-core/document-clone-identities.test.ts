import { requiredFixture } from "./test-assertions.js";
import assert from 'node:assert/strict';
import test from 'node:test';
import {clone, type ElementData} from '../../src/tools/document-core/contracts.js';
import {cloneDocument, decodeNative, encodeNative, newDocument, newLeaf} from '../../src/tools/document-core/document-model.js';
import {makeSemantic, makeSymbol, semanticOf, symbolOf, walkElements} from '../../src/tools/document-core/objects.js';

test('cloning preserves known object extension identities shared with native element locators', () => {
  const source = newDocument('Stable object locations');
  const semantic = makeSemantic({id: 'root-semantic', children: [makeSymbol('x', 'Nested symbol', 'nested-symbol')]}),
    symbol = makeSymbol('y', 'Root symbol', 'root-symbol');
  source.content.main = [semantic, symbol];
  const leaf = newLeaf('Canvas', 'main', 'legacy-only', source.page, {kind: 'canvas', references: []});
  const canvasObject = makeSemantic({id: 'canvas-semantic', children: [makeSymbol('z', 'Canvas symbol', 'canvas-symbol')]});
  leaf.canvas!.nodes.push({id: 'canvas-node', x: 20, y: 30, width: 300, height: 180, content: canvasObject});
  leaf.references = [{id: 'object-reference', sourceFlowId: 'main', anchor: {kind: 'object', elementId: semantic.id!}}];
  source.leaves.push(leaf);
  const before = clone(source), copied = cloneDocument(source, 'Copied'), identities: string[] = [];
  const check = (elements: ElementData[]) => walkElements(elements, element => {
    const known = semanticOf(element) || symbolOf(element);
    if (!known) return;
    assert.equal(known.objectId, element.id);
    assert.ok(!['root-semantic', 'nested-symbol', 'root-symbol', 'canvas-semantic', 'canvas-symbol'].includes(known.objectId));
    identities.push(known.objectId);
  }, {includeSemanticChildren: true});
  check(copied.content.main); check([requiredFixture(requiredFixture(copied.leaves[0]).canvas!.nodes[0]).content]);
  assert.equal(identities.length, 5); assert.equal(new Set(identities).size, 5);
  const copiedAnchor = requiredFixture(requiredFixture(copied.leaves[0]).references![0]).anchor;
  assert.equal(copiedAnchor.kind, 'object');
  if (copiedAnchor.kind === 'object') {
    assert.equal(copiedAnchor.elementId, semanticOf(copied.content.main[0])!.objectId);
  }
  assert.deepEqual(decodeNative(encodeNative(copied)), copied);
  assert.deepEqual(source, before);
});
