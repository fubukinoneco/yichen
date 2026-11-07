import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import test from "node:test";
import vm from "node:vm";

const ui = new URL("../../core/beichen_hub/native_ui/", import.meta.url);
const source = readFileSync(new URL("search-channels.js", ui), "utf8");
const { JSDOM } = createRequire(import.meta.url)("jsdom");
const plain = value => JSON.parse(JSON.stringify(value));
const fixture = (patch = {}) => ({
  schema_version: "1.0", revision: 0, backend: "local_no_api", default_limit: 5,
  request_timeout_seconds: 15, credential_present: false, availability: "available", ...patch,
});
const deferred = () => {
  let resolve, reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
};
const tick = async () => { await new Promise(resolve => setImmediate(resolve)); };

function harness(initial = fixture()) {
  const dom = new JSDOM('<!doctype html><main id="app"></main>', {
    url: "https://hub-search-ui.invalid/channels?v3=model-search", runScripts: "outside-only",
  });
  const win = dom.window, doc = win.document, calls = [];
  let value = initial, nextRead = null, pending = null, confirm = true, active = true, cleanup;
  const context = dom.getInternalVMContext();
  Object.assign(win, {
    app: doc.querySelector("#app"), byId: id => doc.getElementById(id),
    captureSettingsView: () => ({ isCurrent: () => active, onCleanup: callback => { cleanup = callback; }, onBeforeLeave() {} }),
    escapeHtml: value => String(value ?? "").replace(/[&<>"']/g, char => ({
      "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;",
    })[char]),
    jsonBody: body => ({ method: "POST", body: JSON.stringify(body) }),
    memeIcon: name => `<i data-icon="${name}" aria-hidden="true"></i>`,
    api: async (path, options) => {
      assert.equal(path, "/api/search/channels", "the Hub must never use workbench or model channel storage");
      calls.push({ path, body: options ? JSON.parse(options.body) : null });
      if (!options) {
        if (nextRead) { const read = nextRead; nextRead = null; return read.promise; }
        return structuredClone(value);
      }
      pending = deferred();
      return pending.promise;
    },
  });
  win.confirm = () => confirm;
  vm.runInContext(source, context);
  const byId = id => { const node = doc.getElementById(id); assert.ok(node, id); return node; };
  const input = (id, text) => { const node = byId(id); node.value = text; node.dispatchEvent(new win.Event("input", { bubbles: true })); };
  const select = backend => doc.querySelector(`input[name="hub-search-backend"][value="${backend}"]`).click();
  const click = id => byId(id).onclick();
  return {
    doc, win, context, calls, byId, input, select, click,
    mount: () => win.loadSearchChannels(),
    setConfirm: choice => { confirm = choice; },
    readNext: () => { nextRead = deferred(); return nextRead; },
    finish: async (patch = {}) => {
      value = { ...value, revision: value.revision + 1, ...patch };
      assert.ok(pending);
      const current = pending;
      pending = null;
      current.resolve(structuredClone(value));
      await tick();
    },
    fail: error => { assert.ok(pending); pending.reject(error); pending = null; },
    leave: () => { active = false; cleanup?.(); doc.querySelector("#app").textContent = "new settings view"; },
    close: () => dom.window.close(),
  };
}

test("search navigation remains in the forge and dispatches before generic model channels", async () => {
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

test("search projection rejects retired channels and never retains unknown or secret response fields", () => {
  const context = vm.createContext({});
  vm.runInContext(source, context);
  const secret = "must-not-project-test-placeholder";
  assert.deepEqual(plain(context.searchChannelsSnapshot({ ...fixture(), credential_value: secret, workbench_key: secret })), fixture());
  assert.equal(context.searchChannelsSnapshot(fixture({ request_timeout_seconds: 2.5 })).request_timeout_seconds, 2.5);
  for (const backend of ["brave_api", "baidu_html", "bing_rss", "duckduckgo_html", "so360_html"])
    assert.throws(() => context.searchChannelsSnapshot(fixture({ backend })), /search_snapshot_invalid/);
  for (const patch of [{ default_limit: 0 }, { default_limit: 11 }, { request_timeout_seconds: 1 }, { request_timeout_seconds: 61 }, { request_timeout_seconds: Infinity }, { request_timeout_seconds: NaN }, { revision: -1 }])
    assert.throws(() => context.searchChannelsSnapshot(fixture(patch)), /search_snapshot_invalid/);
});

test("selecting DeepSeek immediately exposes a memory-only Key and one save awaits policy then credential CAS", async () => {
  const h = harness(fixture({ request_timeout_seconds: 2.5 }));
  try {
    await h.mount();
    assert.equal(h.doc.querySelectorAll('input[type="radio"]').length, 2);
    assert.equal(h.byId("searchChannelsSave").disabled, true);
    assert.equal(h.byId("searchChannelsTimeout").step, "any");
    assert.doesNotMatch(h.doc.body.textContent, /Brave|百度|地区|安全搜索|时间范围/);
    h.input("searchChannelsLimit", "11");
    assert.equal(h.byId("searchChannelsSave").disabled, true);
    h.input("searchChannelsLimit", "7");
    h.select("deepseek_api");
    assert.equal(h.byId("searchChannelsKey").autocomplete, "off");
    assert.doesNotMatch(h.doc.body.textContent, /先保存搜索设置|更新凭据/);
    const secret = "hub-only-placeholder-key";
    h.input("searchChannelsKey", secret);
    h.select("local_no_api");
    h.select("deepseek_api");
    assert.equal(h.byId("searchChannelsKey").value, secret);
    assert.equal(h.doc.body.innerHTML.includes(secret), false, "a Key cannot be interpolated into markup");
    const save = h.click("searchChannelsSave");
    h.click("searchChannelsSave");
    assert.deepEqual(h.calls.at(-1).body, { expected_revision: 0, mutation_kind: "replace_policy",
      backend: "deepseek_api", default_limit: 7, request_timeout_seconds: 2.5 });
    assert.equal(h.calls.length, 2);
    assert.ok([...h.doc.querySelectorAll("button,input")].every(node => node.disabled));
    await h.finish({ backend: "deepseek_api", default_limit: 7, availability: "dormant" });
    assert.deepEqual(h.calls.at(-1).body, { expected_revision: 1, mutation_kind: "set_credential", credential_value: secret });
    assert.equal(h.byId("searchChannelsKey").value, secret);
    assert.doesNotMatch(h.doc.body.textContent, /搜索设置已保存/);
    assert.equal(h.byId("searchChannelsSave").disabled, true);
    await h.finish({ credential_present: true, availability: "available" });
    await save;
    assert.equal(h.byId("searchChannelsKey").value, "");
    assert.equal(h.calls.filter(call => !call.body).length, 1, "no refresh interrupts the save");
    assert.match(h.doc.body.textContent, /搜索设置已保存/);
    assert.equal(h.doc.body.innerHTML.includes(secret), false);
    assert.equal(h.win.location.href.includes(secret), false);
    assert.equal(h.win.localStorage.length, 0);
    assert.equal(h.win.sessionStorage.length, 0);
  } finally { h.close(); }
});

for (const present of [false, true]) {
  test(`blank Key ${present ? "preserves a dormant credential" : "reports confirmed missing Key"} after switching from 360`, async () => {
    const h = harness(fixture({ credential_present: present }));
    try {
      await h.mount();
      h.select("deepseek_api");
      assert.match(h.doc.body.textContent, /留空保留已保存的密钥；尚未配置时需填写/);
      const save = h.click("searchChannelsSave");
      await h.finish({ backend: "deepseek_api", availability: present ? "available" : "dormant" });
      await save;
      assert.equal(h.calls.length, 2);
      if (present) assert.equal(h.doc.querySelector('[role="alert"]'), null);
      else assert.match(h.doc.querySelector('[role="alert"]').textContent, /设置已保存，但尚未配置 API Key/);
      assert.equal(h.doc.querySelector('input[value="deepseek_api"]').checked, true);
    } finally { h.close(); }
  });
}

test("existing DeepSeek rotates with the same save, preserves blank Keys and clears only by explicit operation", async () => {
  const h = harness(fixture({ backend: "deepseek_api", credential_present: true }));
  try {
    await h.mount();
    h.input("searchChannelsLimit", "8");
    const policy = h.click("searchChannelsSave");
    await h.finish({ default_limit: 8 });
    await policy;
    assert.equal(h.calls.at(-1).body.mutation_kind, "replace_policy");
    h.input("searchChannelsKey", "rotation-placeholder-key");
    const rotate = h.click("searchChannelsSave");
    assert.deepEqual(h.calls.at(-1).body, { expected_revision: 1, mutation_kind: "set_credential", credential_value: "rotation-placeholder-key" });
    await h.finish();
    await rotate;
    h.setConfirm(false);
    h.click("searchChannelsClearKey");
    assert.equal(h.calls.length, 3);
    h.setConfirm(true);
    const clear = h.click("searchChannelsClearKey");
    assert.deepEqual(h.calls.at(-1).body, { expected_revision: 2, mutation_kind: "clear_credential" });
    await h.finish({ credential_present: false, availability: "dormant" });
    await clear;
    assert.equal(h.byId("searchChannelsClearKey").disabled, true);
    h.select("local_no_api");
    const local = h.click("searchChannelsSave");
    await h.finish({ backend: "local_no_api", availability: "available" });
    await local;
    assert.equal(h.calls.at(-1).body.mutation_kind, "replace_policy");
  } finally { h.close(); }
});

for (const step of [1, 2]) for (const unknown of [false, true]) {
  test(`step ${step} ${unknown ? "unknown" : "rejected"} retains drafts and confirmed progress without false success or retry`, async () => {
    const h = harness();
    try {
      await h.mount();
      h.select("deepseek_api");
      h.input("searchChannelsKey", "preserved-placeholder-key");
      const save = h.click("searchChannelsSave");
      if (step === 2) await h.finish({ backend: "deepseek_api", availability: "dormant" });
      h.fail(new Error(unknown ? "raw-private-error-placeholder" : "hub.search.revision_conflict: secret-in-error"));
      await save;
      assert.equal(h.calls.filter(call => call.body).length, step);
      assert.equal(h.byId("searchChannelsKey").value, "preserved-placeholder-key");
      assert.doesNotMatch(h.doc.body.textContent, /raw-private|secret-in-error|preserved-placeholder-key/);
      if (step === 2) assert.match(h.doc.body.textContent, /搜索设置已保存，但凭据/);
      else assert.doesNotMatch(h.doc.body.textContent, /搜索设置已保存/);
      assert.match(h.doc.body.textContent, step === 2 ? /设置版本 r1/ : /设置版本 r0/);
      if (unknown) assert.match(h.doc.body.textContent, /结果尚未确认/);
      else assert.doesNotMatch(h.doc.body.textContent, /结果尚未确认/);
      assert.equal(h.byId("searchChannelsSave").disabled, true);
      h.click("searchChannelsSave");
      assert.equal(h.calls.filter(call => call.body).length, step);
      const read = h.readNext(), reading = h.click("searchChannelsRefresh");
      read.resolve(fixture({ revision: 20, backend: "deepseek_api" }));
      await reading;
      assert.equal(h.byId("searchChannelsKey").value, "preserved-placeholder-key");
      assert.equal(h.calls.filter(call => call.body).length, step);
      assert.equal(h.byId("searchChannelsSave").disabled, false);
      assert.match(h.doc.body.textContent, /设置版本 r20/);
    } finally { h.close(); }
  });
}

test("refresh retains drafts, invalid replies stay unknown, and late responses cannot overwrite a new settings view", async () => {
  const h = harness();
  try {
    await h.mount();
    h.input("searchChannelsLimit", "8");
    h.select("deepseek_api");
    h.input("searchChannelsKey", "draft-placeholder-key");
    await h.click("searchChannelsRefresh");
    assert.equal(h.byId("searchChannelsLimit").value, "8");
    assert.equal(h.byId("searchChannelsKey").value, "draft-placeholder-key");
    assert.match(h.doc.body.textContent, /刷新没有替换未保存/);
    const save = h.click("searchChannelsSave");
    await h.finish({ backend: "local_no_api" });
    await save;
    assert.match(h.doc.body.textContent, /结果尚未确认/);
    assert.equal(h.byId("searchChannelsSave").disabled, true);
    assert.equal(h.byId("searchChannelsKey").value, "draft-placeholder-key");
    const read = h.readNext(), reading = h.click("searchChannelsRefresh");
    h.leave();
    read.resolve(fixture({ revision: 100 }));
    await reading;
    assert.equal(h.doc.querySelector("#app").textContent, "new settings view");
  } finally { h.close(); }
});
