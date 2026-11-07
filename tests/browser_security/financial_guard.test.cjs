const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const { test } = require('node:test');

const root = path.resolve(__dirname, '../..');
const policy = fs.readFileSync(path.join(root, 'core/browser_security/financial_policy.json'), 'utf8');
const script = fs.readFileSync(path.join(root, 'core/browser_security/financial_guard.js'), 'utf8')
  .replace('__YICHEN_FINANCIAL_POLICY__', policy);
const cases = JSON.parse(fs.readFileSync(path.join(root, 'core/browser_security/financial_policy_cases.json'), 'utf8'));

function realm(url, source = script) {
  const calls = [];
  const events = {};
  const location = { href: url, replace(next) { this.href = next; calls.push('replace'); } };
  const history = {};
  for (const method of ['pushState', 'replaceState']) {
    history[method] = (_state, _unused, next) => { location.href = new URL(next, location.href).href; };
  }
  const context = vm.createContext({
    URL, location, history,
    window: { stop() { calls.push('stop'); } },
    document: { documentElement: { replaceChildren() { calls.push('clear'); } } },
    addEventListener(name, callback) { events[name] = callback; },
  });
  vm.runInContext(source, context);
  return { context, calls, events, location, history };
}

test('document/iframe guard matches the shared URL hard-gate cases', () => {
  for (const { url, allowed } of cases) {
    const state = realm(url);
    assert.equal(state.calls.length === 0, allowed, url);
  }
});

test('merchant history navigation cannot load a financial SPA route', () => {
  const state = realm('https://mall.example/products');
  state.history.pushState({}, '', '/cart');
  assert.equal(state.location.href, 'https://mall.example/cart');
  assert.throws(() => state.history.pushState({}, '', '/checkout'), /financial_destination_denied/);
  assert.throws(() => state.history.replaceState({}, '', '#/wallet'), /financial_destination_denied/);
  assert.equal(state.location.href, 'https://mall.example/cart');
});

test('hash/popstate denial clears the document and immutable read guard denies before cleanup', () => {
  const state = realm('https://mall.example/products');
  state.location.href = 'https://mall.example/#/wallet';
  assert.equal(state.context.__yichen_nonfinancial_document_v1(), false);
  assert.throws(() => vm.runInContext("Object.defineProperty(globalThis, '__yichen_nonfinancial_document_v1', {value: () => true})", state.context));
  state.events.hashchange();
  assert.deepEqual(state.calls, ['stop', 'clear', 'replace']);
  assert.equal(state.location.href, 'about:blank');
});

test('missing policy fails closed instead of silently enabling browsing', () => {
  const broken = script.replace(policy, 'null');
  const state = realm('https://mall.example/products', broken);
  assert.deepEqual(state.calls, ['stop', 'clear', 'replace']);
  assert.equal(state.context.__yichen_nonfinancial_document_v1(), false);
  assert.equal(state.location.href, 'about:blank');
});
