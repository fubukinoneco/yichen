import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import test from "node:test";

const { JSDOM } = createRequire(import.meta.url)("jsdom");
const source = ["model-connection.js", "model.js"].map(name => readFileSync(new URL("../../core/beichen_hub/native_ui/" + name, import.meta.url), "utf8")).join("\n");

test("native model-row probes are explicit, saved-only, fenced and sanitized", async () => {
  const dom = new JSDOM("<main id='host'></main>", { runScripts: "outside-only" });
  const { window } = dom;
  const calls = [];
  let finish;
  Object.assign(window, {
    escapeHtml: value => String(value ?? "").replace(/[&<>"']/g, c => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]),
    jsonBody: value => value,
    api: (path, body) => { calls.push({ path, body }); return new Promise(resolve => { finish = resolve; }); },
  });
  window.eval(source);
  const host = window.document.getElementById("host");
  const channel = { channel_id: "saved" }, model = { model_id: "model" };
  host.innerHTML = window.modelConnectionTestHtml(channel, model);
  window.bindModelConnectionTests(host, channel);
  try {
    assert.equal(calls.length, 0, "render must not call user providers");
    let button = host.querySelector("button");
    const pending = button.onclick();
    await button.onclick();
    assert.equal(calls.length, 1);
    assert.equal(calls[0].path, "/api/llm/models/test");
    assert.equal(JSON.stringify(calls[0].body), JSON.stringify({ channel_id: "saved", model_id: "model" }));
    assert.equal(button.disabled, true);
    finish({ status: "success", code: "connection_ok", operation: "chat", elapsed_ms: 7 });
    await pending;
    assert.match(host.textContent, /连接成功 · chat · 7 ms/u);
    host.dispatchEvent(new window.Event("input", { bubbles: true }));
    assert.equal(button.disabled, true, "unsaved edits cannot silently test stale configuration");
    assert.equal(host.querySelector("[role='status']").textContent, "");
    host.innerHTML = window.modelConnectionTestHtml(channel, model);
    window.bindModelConnectionTests(host, channel, false);
    button = host.querySelector("button");
    await button.onclick();
    assert.equal(calls.length, 1, "new unsaved model cannot dispatch");
    host.innerHTML = window.modelConnectionTestHtml(channel, model);
    window.api = async () => { throw new Error("private provider error with raw key"); };
    window.bindModelConnectionTests(host, channel);
    await host.querySelector("button").onclick();
    assert.match(host.textContent, /连接测试失败/u);
    assert.doesNotMatch(host.textContent, /private|provider|raw key/u);
    assert.doesNotMatch(source, /id="enabled"|启用渠道/u);
    assert.match(source, /启用视觉转述|启用 TTS|启用 STT/u);
  } finally {
    dom.window.close();
  }
});
