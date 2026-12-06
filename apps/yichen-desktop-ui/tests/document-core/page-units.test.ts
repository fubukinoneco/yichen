import { requiredFixture } from "./test-assertions.js";
import assert from 'node:assert/strict';
import test from 'node:test';
import {clone, emptyFlow, type PageUnit} from '../../src/tools/document-core/contracts.js';
import {newDocument, validateDocument} from '../../src/tools/document-core/document-model.js';
import {assertPageUnitBoundaries, combinePageUnit, stampPageUnit} from '../../src/tools/document-core/page-units.js';
import {inkOf, makeInk} from '../../src/tools/document-core/ink-object.js';

test('an explicit template group is frozen source pages combined into a single continuous body', () => {
  const unit: PageUnit = {version: 1, name: 'Two-page template', sourceId: 'private-template', pages: [emptyFlow(), emptyFlow()]};
  requiredFixture(unit.pages[0]).main = [{id: 'first', value: 'First template page'}];
  requiredFixture(unit.pages[1]).main = [{id: 'second', value: 'Second template page'}];
  const original = clone(unit), pages = stampPageUnit(unit), content = combinePageUnit(pages);
  assert.equal(content.main.filter(element => element.type === 'pageBreak').length, 1);
  assert.equal(requiredFixture(content.main[0]).value, 'First template page');
  assert.equal(requiredFixture(content.main[2]).value, 'Second template page');
  assert.notEqual(requiredFixture(content.main[0]).id, 'first');
  const doc = newDocument('Template document', content);
  doc.pageUnit = clone(unit);
  // Natural content growth only changes the continuous flow, never replicates template source.
  doc.content.main.push({value: 'Natural continuation '.repeat(2000)});
  assert.equal(validateDocument(doc).content.main.filter(element => element.type === 'pageBreak').length, 1);
  assert.deepEqual(unit, original);
  assert.deepEqual(doc.pageUnit, original);
});

test('each explicit stamp renews real ink source identities together with its visible object', () => {
  const ink = makeInk({id: 'ink.original', width: 300, height: 180,
    strokes: [{id: 'stroke.original', color: '#112233', width: 3, points: [{x: 10, y: 10, pressure: .7}]}],
    slots: [{id: 'slot.original', label: 'Text', text: 'A real slot', x: 20, y: 40, width: 160, height: 60, fontSize: 16, color: '#223344'}],
  });
  const unit: PageUnit = {version: 1, name: 'Ink page', pages: [{header: [], main: [ink], footer: []}]};
  const first = requiredFixture(stampPageUnit(unit)[0]).main[0], second = requiredFixture(stampPageUnit(unit)[0]).main[0];
  assert.equal(requiredFixture(first).id, inkOf(first)!.objectId);
  assert.notEqual(requiredFixture(first).id, requiredFixture(second).id);
  assert.notEqual(requiredFixture(inkOf(first)!.strokes[0]).id, requiredFixture(inkOf(second)!.strokes[0]).id);
  assert.notEqual(requiredFixture(inkOf(first)!.slots[0]).id, requiredFixture(inkOf(second)!.slots[0]).id);
  assert.deepEqual(requiredFixture(inkOf(first)!.strokes[0]).points, requiredFixture(inkOf(ink)!.strokes[0]).points);
  assert.doesNotThrow(() => newDocument('Generated ink is passive', {header: [], main: [requiredFixture(first)], footer: []}));
});

test('template boundaries reject ambiguous physical pages and leave ordinary overflow to the engine', () => {
  const first = emptyFlow(), differentHeader = emptyFlow();
  differentHeader.header = [{value: 'Different'}];
  assert.throws(() => assertPageUnitBoundaries([first, differentHeader]), /header and footer/);
  const internalBreak = emptyFlow();
  internalBreak.main = [{type: 'pageBreak', value: '\n'}];
  assert.throws(() => combinePageUnit([internalBreak]), /internal page break/);
  const blank = combinePageUnit([emptyFlow(), emptyFlow()]);
  assert.equal(blank.main.filter(element => element.type === 'pageBreak').length, 1);
});
