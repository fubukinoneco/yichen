import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import { FullPageLayer, shouldCloseFullPageOnEscape } from "../src/ui/full-page-layer.js";

test("full-page escape belongs to IME and inner editors before the host", () => {
  const escape = { key: "Escape", defaultPrevented: false, isComposing: false, keyCode: 27 };
  assert.equal(shouldCloseFullPageOnEscape(escape), true);
  assert.equal(shouldCloseFullPageOnEscape({ ...escape, defaultPrevented: true }), false);
  assert.equal(shouldCloseFullPageOnEscape({ ...escape, isComposing: true }), false);
  assert.equal(shouldCloseFullPageOnEscape({ ...escape, keyCode: 229 }), false);
  assert.equal(shouldCloseFullPageOnEscape({ ...escape, key: "Enter", keyCode: 13 }), false);
  assert.equal(shouldCloseFullPageOnEscape(escape, true), false);
});

test("an instance full-page projection can omit unrelated terminal content", () => {
  const html = renderToStaticMarkup(<FullPageLayer title="笔记本" onClose={() => {}} showTerminal={false}>
    <div data-notebook-instance="notebook-01" />
  </FullPageLayer>);
  assert.match(html, /data-notebook-instance="notebook-01"/);
  assert.match(html, /aria-label="关闭笔记本"/);
  assert.doesNotMatch(html, /full-page-terminal/);
});
