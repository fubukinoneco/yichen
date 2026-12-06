const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const vm = require('node:vm');

const source = fs.readFileSync(path.join(__dirname,
  '../crates/yichen-webview-native/src/windows_native/local_document_guard/model.rs'), 'utf8');
const [, operation] = source.match(/const OPERATE: &str = r#"([\s\S]*?)"#;/);

test('draining a pending mutation permanently invalidates the observation', () => {
  const documentUrl = 'yichen-doc://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/index.html';
  const nonce = 'b'.repeat(32);
  const context = vm.createContext({
    location: { href: documentUrl }, window: {}, innerWidth: 640, innerHeight: 480,
    scrollX: 0, scrollY: 0, NodeFilter: { SHOW_ELEMENT: 1 },
    document: { createTreeWalker: () => ({ currentNode: null }) },
  });
  context.top = context.window;
  let records = [];
  const state = {
    nonce, source: documentUrl, viewport: [640, 480], scroll: [0, 0], changed: false,
    observer: { takeRecords: () => records.splice(0) },
  };
  context.__yichenLocalDocument = state;
  const operate = vm.runInContext(`(${operation})`, context);

  assert.equal(operate(documentUrl, nonce, ['capture']), 'ready');
  records.push({ type: 'childList' });
  assert.equal(operate(documentUrl, nonce, ['click', 0]), 'stale');
  assert.equal(records.length, 0);
  assert.equal(state.changed, true);
  assert.equal(operate(documentUrl, nonce, ['capture']), 'stale');
});
