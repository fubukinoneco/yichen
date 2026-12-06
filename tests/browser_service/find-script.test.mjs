import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { JSDOM } from "jsdom";

const source = readFileSync(
  new URL("../../apps/yichen-desktop/src-tauri/src/browser_service/scripts.rs", import.meta.url),
  "utf8",
);
const common = /const COMMON: &str = r#"([\s\S]+?)"#;/.exec(source)?.[1];
const find = /fn find_script\([\s\S]+?r#"([\s\S]+?)"#/.exec(source)?.[1];
assert.ok(common && find, "read the production find script templates");

function finder(t) {
  const { window } = new JSDOM(
    `<style>button, input { opacity: 1; }</style>
     <button id="plain">Activate</button>
     <button id="partial">Activate now</button>
     <button id="named" aria-label="Named fixture action">Different visible copy</button>
     <label>Sample field <input id="input" value="Seeded input value"></label>
     <label>Other field <input type="password" value="Fixture password"></label>`,
    { runScripts: "outside-only", url: "https://fixture.example/check" },
  );
  t.after(() => window.close());
  // jsdom has DOM label/value behavior but no rendering or layout.
  Object.defineProperty(window.HTMLElement.prototype, "innerText", {
    get() { return this.textContent; },
  });
  const bounds = { x: 0, y: 0, width: 64, height: 24 };
  window.HTMLElement.prototype.getBoundingClientRect = () => bounds;
  window.HTMLElement.prototype.getClientRects = () => [bounds];
  const state = window.eval(`(() => { ${common}\nreturn state; })()`);
  return (text, semanticRole, exact = true, maximumMatches = 2) => {
    const args = {
      documentToken: state.token, text, semanticRole, exact,
      maximumMatches, maximumScannedElements: 4_096,
    };
    const body = find.replace(/\{arguments\}|\{\{|\}\}/g, (token) =>
      token === "{arguments}" ? JSON.stringify(args) : token[0]);
    const result = window.eval(`(() => { ${common}\n${body} })()`);
    return Array.from(result.element_ids, (id) => state.elements.get(id).element.id);
  };
}

test("exact plain button text matches once even when the fallback label repeats it", (t) => {
  const find = finder(t);
  assert.deepEqual(find("Activate", "button"), ["plain"]);
  assert.deepEqual(find("Activate Activate", "button"), []);
});

test("exact accessible label and visible text are independent normalized candidates", (t) => {
  const find = finder(t);
  assert.deepEqual(find(" NAMED  fixture action ", "button"), ["named"]);
  assert.deepEqual(find("Different visible copy", "button"), ["named"]);
  assert.deepEqual(find("Named fixture action", "textbox"), []);
});

test("exact input value matches separately from its label without reading passwords", (t) => {
  const find = finder(t);
  assert.deepEqual(find("Seeded input value", "textbox"), ["input"]);
  assert.deepEqual(find("Fixture password", "textbox"), []);
});

test("exact rejects substrings; non-exact preserves concatenation, order, and limit", (t) => {
  const find = finder(t);
  assert.deepEqual(find("Named fixture", "button"), []);
  assert.deepEqual(find("action different", "button", false), ["named"]);
  assert.deepEqual(find("Activate", "button", false), ["plain", "partial"]);
  assert.deepEqual(find("Activate", "button", false, 1), ["plain"]);
});
