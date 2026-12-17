import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import test from "node:test";
import vm from "node:vm";

const ui = new URL("../../core/beichen_hub/native_ui/", import.meta.url);
const source = readFileSync(new URL("search-channels.js", ui), "utf8");
const { JSDOM } = createRequire(import.meta.url)("jsdom");
const plain = value => JSON.parse(JSON.stringify(value));
const tick = () => new Promise(resolve => setImmediate(resolve));
const row = (channel_id, patch = {}) => ({
  channel_id, enabled: true, default_limit: 5, request_timeout_seconds: 15, credential_present: false,
  availability: channel_id === "local_no_api" ? "available" : "dormant", ...patch,
});
const fixture = (patch = {}) => ({
  schema_version: "2.0", revision: 0, channels: [row("local_no_api"), row("deepseek_api")],
  primary: { beichen: "local_no_api", workbench: "local_no_api" }, ...patch,
});
const configured = () => fixture({
  channels: [row("local_no_api"), row("deepseek_api", { credential_present: true, availability: "available" })],
});

function harness(initial = fixture()) {
  const dom = new JSDOM('<!doctype html><main id="app"></main>', {
    url: "https://hub-search-ui.invalid/channels?v3=model-search", runScripts: "outside-only",
  });
  const win = dom.window, doc = win.document, calls = [], guards = [];
  let value = initial, pending = null, confirm = true, active = true, cleanup;
  const viewScope = { isCurrent: () => active, onCleanup: callback => { cleanup = callback; }, onBeforeLeave: guard => guards.push(guard) };
  const context = dom.getInternalVMContext();
  Object.assign(win, {
    app: doc.querySelector("#app"), byId: id => doc.getElementById(id),
    captureSettingsView: () => viewScope,
    escapeHtml: value => String(value ?? "").replace(/[&<>"']/g, char => ({
      "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;",
    })[char]),
    jsonBody: body => ({ method: "POST", body: JSON.stringify(body) }),
    memeIcon: name => `<i data-icon="${name}" aria-hidden="true"></i>`,
    api: async (path, options) => {
      assert.equal(path, "/api/search/channels", "both surfaces use the same owner");
      calls.push(options ? JSON.parse(options.body) : null);
      if (!options) return structuredClone(value);
      return new Promise((resolve, reject) => { pending = { resolve, reject }; });
    },
  });
  win.confirm = () => confirm;
  vm.runInContext(source, context);
  const byId = id => { const node = doc.getElementById(id); assert.ok(node, id); return node; };
  const input = (id, text) => {
    const node = byId(id);
    node.value = text;
    node.dispatchEvent(new win.Event("input", { bubbles: true }));
  };
  const choose = channel => doc.querySelector(`[data-search-channel="${channel}"]`).click();
  const submit = (selector = "#searchChannelsForm") => doc.querySelector(selector).onsubmit({ preventDefault() {} });
  return {
    doc, win, calls, byId, input, choose, submit,
    mount: () => win.loadSearchChannels(),
    mountPrimary: () => win.mountBeichenPrimarySearch(win.app, viewScope),
    setConfirm: choice => { confirm = choice; },
    guardKinds: () => guards.map(guard => guard()?.kind).filter(Boolean),
    setValue: next => { value = next; },
    finish: patch => { assert.ok(pending); value = { ...value, revision: value.revision + 1, ...patch }; pending.resolve(structuredClone(value)); pending = null; },
    fail: error => { assert.ok(pending); pending.reject(error); pending = null; },
    leave: () => { active = false; cleanup?.(); win.app.textContent = "new settings view"; },
    close: () => dom.window.close(),
  };
}

test("search channels are a single dedicated navigation page, not a model route", async () => {
  const context = vm.createContext({ URLSearchParams, location: { search: "?v3=model-search" }, path: "/channels" });
  vm.runInContext(readFileSync(new URL("navigation.js", ui), "utf8"), context);
  assert.equal(vm.runInContext("v3Routes['model-search']", context), "/channels");
  assert.equal(vm.runInContext("v3Category()", context), "forge");
  assert.equal(vm.runInContext("v3Sections.forge.groups.find(g => g.label === '模型渠道').items.filter(i => i[0] === 'model-search').length", context), 1);
  const calls = [];
  Object.assign(context, {
    initV3Navigation() {}, mountV3PageFrame() {}, embedded: true,
    app: { setAttribute() {}, removeAttribute() {}, querySelector() { return null; } },
    document: { body: { classList: { toggle() {} } } },
    loadSearchChannels: async () => calls.push("search"), loadForgeChannels: async () => calls.push("models"), ensureV3RefreshToolbar() {},
  });
  await vm.runInContext(readFileSync(new URL("bootstrap.js", ui), "utf8"), context);
  assert.deepEqual(calls, ["search"]);
});

test("the editor supports independent provider rows and saves settings and key in one CAS", async () => {
  const h = harness();
  try {
    await h.mount();
    const rows = h.doc.querySelectorAll(".masterList .selectChannel");
    assert.equal(rows.length, 2);
    assert.equal(h.doc.querySelector("select,input[type=radio]"), null, "there is no global primary selector");
    assert.equal(h.doc.querySelector("input[type=password]"), null, "360 has no key");
    assert.equal(h.byId("searchChannelsEnabled").disabled, true, "an active primary cannot be disabled");
    h.choose("deepseek_api");
    assert.equal(h.byId("searchChannelsKey").autocomplete, "off");
    h.input("searchChannelsLimit", "11");
    assert.equal(h.byId("searchChannelsSave").disabled, true);
    h.input("searchChannelsLimit", "7");
    h.input("searchChannelsTimeout", "2.5");
    const key = "native-search-fixture-key";
    h.input("searchChannelsKey", key);
    h.setConfirm(false);
    h.choose("local_no_api");
    assert.equal(h.byId("searchChannelsKey").value, key);
    assert.equal(h.doc.body.innerHTML.includes(key), false);
    const send = h.submit();
    h.submit();
    assert.deepEqual(h.calls, [null, { expected_revision: 0, mutation_kind: "update_channel", channel_id: "deepseek_api",
      default_limit: 7, request_timeout_seconds: 2.5, enabled: true, credential_value: key }]);
    assert.ok(h.guardKinds().includes("block"));
    assert.ok([...h.doc.querySelectorAll("button,input")].every(node => node.disabled));
    h.finish({ channels: [row("local_no_api"), row("deepseek_api", { credential_present: true, availability: "available",
      default_limit: 7, request_timeout_seconds: 2.5 })] });
    await send;
    assert.equal(h.byId("searchChannelsKey").value, "");
    assert.match(h.doc.body.textContent, /搜索渠道已保存/);
    assert.equal(h.win.location.href.includes(key), false);
    assert.equal(h.win.localStorage.length, 0);
    assert.equal(h.win.sessionStorage.length, 0);
    h.choose("local_no_api");
    assert.equal(h.byId("searchChannelsLimit").value, "5");
  } finally { h.close(); }
});

test("blank DeepSeek input preserves the key and clear is explicit", async () => {
  const h = harness(configured());
  try {
    await h.mount();
    h.choose("deepseek_api");
    h.input("searchChannelsLimit", "8");
    const save = h.submit();
    assert.equal("credential_value" in h.calls.at(-1), false);
    h.finish({ channels: [row("local_no_api"), row("deepseek_api", {
      default_limit: 8, credential_present: true, availability: "available",
    })] });
    await save;
    const clear = () => h.byId("searchChannelsClearKey").onclick();
    h.setConfirm(false);
    clear();
    assert.equal(h.calls.length, 2);
    h.setConfirm(true);
    const clearing = clear();
    assert.deepEqual(h.calls.at(-1), { expected_revision: 1, mutation_kind: "clear_channel_credential", channel_id: "deepseek_api" });
    h.finish({ channels: [row("local_no_api"), row("deepseek_api", { default_limit: 8 })] });
    await clearing;
    assert.equal(h.byId("searchChannelsClearKey").disabled, true);
  } finally { h.close(); }
});

test("unknown saves preserve local input and require explicit readback without an automatic retry", async () => {
  const h = harness();
  try {
    await h.mount();
    h.choose("deepseek_api");
    const key = "draft-fixture-key";
    h.input("searchChannelsKey", key);
    const pending = h.submit();
    h.fail(new Error("do-not-project-raw-error-or-key"));
    await pending;
    assert.equal(h.byId("searchChannelsSave").disabled, true);
    assert.equal(h.byId("searchChannelsKey").value, key);
    assert.match(h.doc.body.textContent, /尚未确认/);
    assert.doesNotMatch(h.doc.body.textContent, /do-not-project|draft-fixture-key/);
    assert.deepEqual(h.guardKinds(), ["confirm"]);
    h.submit();
    assert.equal(h.calls.filter(Boolean).length, 1);
    h.setValue({ ...configured(), revision: 1 });
    await h.byId("searchChannelsRefresh").onclick();
    assert.equal(h.byId("searchChannelsKey").value, key);
    assert.equal(h.calls.filter(Boolean).length, 1);
    const retry = h.submit();
    assert.equal(h.calls.at(-1).expected_revision, 1);
    h.leave();
    h.finish({});
    await retry;
    await tick();
    assert.equal(h.doc.body.textContent, "new settings view");
  } finally { h.close(); }
});

test("Beichen model settings change only Beichen's primary and reject unrelated changes in the receipt", async () => {
  const h = harness(configured());
  try {
    await h.mountPrimary();
    const current = () => h.doc.querySelector("select");
    const save = () => h.submit("form");
    assert.equal(current().value, "local_no_api");
    current().value = "deepseek_api";
    current().dispatchEvent(new h.win.Event("change", { bubbles: true }));
    const pending = save();
    assert.deepEqual(h.calls.at(-1), { expected_revision: 0, mutation_kind: "set_primary", consumer: "beichen", channel_id: "deepseek_api" });
    h.finish({ primary: { beichen: "deepseek_api", workbench: "local_no_api" } });
    await pending;
    assert.equal(current().value, "deepseek_api");
    assert.match(h.doc.body.textContent, /主搜索渠道已保存/);
    current().value = "local_no_api";
    current().dispatchEvent(new h.win.Event("change", { bubbles: true }));
    const inconclusive = save();
    h.finish({ primary: { beichen: "local_no_api", workbench: "deepseek_api" } });
    await inconclusive;
    assert.match(h.doc.body.textContent, /尚未确认/);
    assert.equal(h.doc.querySelector("button[type=submit]").disabled, true);
  } finally { h.close(); }
});

test("private snapshots never retain unknown response fields and reject invalid rows", () => {
  const context = vm.createContext({});
  vm.runInContext(source, context);
  const sample = configured();
  assert.deepEqual(plain(context.searchChannelsSnapshot({ ...sample, api_key: "never-copy-this",
    channels: sample.channels.map(item => ({ ...item, credential_value: "never-copy-this" })) })), sample);
  for (const invalid of [
    fixture({ revision: -1 }), fixture({ channels: [row("local_no_api"), row("brave_api")] }),
    fixture({ channels: [row("local_no_api", { availability: "disabled", enabled: false }), row("deepseek_api")] }),
    fixture({ channels: [row("local_no_api"), row("deepseek_api", { request_timeout_seconds: Infinity })] }),
  ]) assert.throws(() => context.searchChannelsSnapshot(invalid), /search_snapshot_invalid/);
});
