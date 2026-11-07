import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import test from "node:test";

const { JSDOM } = createRequire(import.meta.url)("jsdom");
const source = name => readFileSync(new URL("../../core/beichen_hub/native_ui/" + name, import.meta.url), "utf8");
const plain = value => JSON.parse(JSON.stringify(value));
const deferred = () => {
  let resolve, reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
};
const tick = () => new Promise(resolve => setImmediate(resolve));

function harness(view, scripts, api) {
  const dom = new JSDOM('<!doctype html><main id="app"></main>', {
    url: "https://native-settings.invalid/channels?v3=" + view, runScripts: "outside-only",
  });
  const win = dom.window, guards = [], cleanups = [], pagers = new Map();
  let current = true;
  Object.assign(win, {
    app: win.document.querySelector("#app"), byId: id => win.document.getElementById(id),
    v3View: view, embedded: false, DEFAULT_PAGE_SIZE: 20,
    api, jsonBody: body => plain(body),
    escapeHtml: value => String(value ?? "").replace(/[&<>"']/g, char => ({
      "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;",
    })[char]),
    routeValue: route => JSON.stringify([route.channel_id, route.model_id]),
    parseRouteValue: JSON.parse, routeLabel: route => route.model_id,
    mountV3PageFrame() {}, ensureV3RefreshToolbar() {},
    refreshToolbarMarkup: () => "<div></div>",
    createRefreshController: () => ({ bind() {} }),
    normalizePageState: (state, total) => ({
      ...state, pageCount: Math.max(1, Math.ceil(total / state.pageSize)), total,
    }),
    renderPager: (host, state, total, onChange) => pagers.set(host.id, { state, total, onChange }),
    captureSettingsView: () => ({
      isCurrent: () => current,
      onCleanup: cleanup => cleanups.push(cleanup),
      onBeforeLeave: guard => guards.push(guard),
    }),
  });
  win.confirm = () => true;
  for (const script of scripts) win.eval(source(script));
  const byId = id => { const element = win.document.getElementById(id); assert.ok(element, id); return element; };
  return {
    win, byId, pagers,
    input(id, value) { const element = byId(id); element.value = value; element.dispatchEvent(new win.Event("input", { bubbles: true })); },
    click: id => byId(id).onclick(),
    guardKinds: () => guards.map(guard => guard()?.kind).filter(Boolean),
    leave() { current = false; for (const cleanup of cleanups) cleanup(); },
    close() { dom.window.close(); },
  };
}

function modelHarness(view = "model-home") {
  const channel = {
    channel_id: "saved-chat", provider_id: "openai", adapter: "openai", channel_role: "chat", enabled: true,
    base_url: "https://models.invalid/v1", auth_kind: "bearer", api_key_present: true,
    max_concurrent: 1, headers: {}, options: { api_variant: "responses" },
    models: [{ model_id: "m1", provider_model: "model-one", operations: ["chat"], capabilities: [], default_parameters: {} }],
  };
  const route = { channel_id: channel.channel_id, model_id: "m1", selectable: true, credential_ready: true };
  let module = { personality_model: { status: "ready", revision: 1, user_max_concurrency: 1, binding: route } };
  let settings = { roles: { primary_chat: route }, role_routes: { primary_chat: [route] }, selected: route };
  const calls = [];
  let pause = null;
  const api = async (path, body) => {
    calls.push([path, body]);
    if (path === "/api/llm/channels") return { channels: [plain(channel)], operations: ["chat"] };
    if (path === "/api/settings") {
      if (body) settings = { ...settings, roles: { ...settings.roles, ...body.roles } };
      return plain(settings);
    }
    if (path === "/api/module01/settings") {
      if (!body) return plain(module);
      if (pause) await pause.promise;
      module = { personality_model: {
        ...module.personality_model, revision: module.personality_model.revision + 1,
        binding: { enabled: true, channel_id: body.personality_model.channel_id, model_id: body.personality_model.model_id },
      } };
      return { settings: plain(module), receipt: { receipt_id: "test-only-receipt" } };
    }
    throw new Error("unexpected test API " + path);
  };
  const h = harness(view, ["model-connection.js", "model-local-speech.js", "model.js"], api);
  return { ...h, calls, pauseWrite: () => { pause = deferred(); return pause; }, mount: () => h.win.loadForgeChannels() };
}

test("saving the primary model waits for completion and preserves the specialist draft", async () => {
  const h = modelHarness();
  try {
    await h.mount();
    const prompt = h.byId("roleVisionPromptHome");
    h.input("roleVisionPromptHome", "unsaved specialist draft");
    const pause = h.pauseWrite(), pending = h.click("savePrimaryModel");
    await tick();
    assert.ok(h.guardKinds().includes("block"));
    assert.equal(h.byId("saveSpecialistModels").disabled, true);
    assert.equal(prompt.value, "unsaved specialist draft");
    assert.equal(h.calls.filter(([path, body]) => path === "/api/module01/settings" && body).length, 1);
    pause.resolve();
    await pending;
    assert.equal(h.byId("roleVisionPromptHome"), prompt, "a group save must not recreate unrelated inputs");
    assert.equal(prompt.value, "unsaved specialist draft");
    assert.match(h.byId("primaryModelAction").textContent, /已保存并回读确认/);
    assert.ok(h.guardKinds().includes("confirm"), "the other group's draft must remain dirty");
    assert.equal(h.byId("saveSpecialistModels").disabled, false);
  } finally { h.close(); }
});

test("model row rerenders cannot reenable probes against a dirty connection", async () => {
  const h = modelHarness("model-chat");
  try {
    await h.mount();
    assert.equal(h.byId("roleChannelEditor").querySelector(".testModelConnection").disabled, false);
    h.input("baseUrl", "https://draft.invalid/v1");
    assert.equal(h.byId("roleChannelEditor").querySelector(".testModelConnection").disabled, true);
    await h.click("addRoleChannelModel");
    assert.ok([...h.byId("roleChannelEditor").querySelectorAll(".testModelConnection")].every(button => button.disabled));
    const parameters = h.byId("roleChannelModels").querySelector(".modelParams");
    parameters.value = "{ invalid draft";
    const count = h.byId("roleChannelModels").querySelectorAll(".modelRow").length;
    await h.click("addRoleChannelModel");
    assert.equal(h.byId("roleChannelModels").querySelectorAll(".modelRow").length, count);
    assert.equal(parameters.value, "{ invalid draft");
    assert.match(h.byId("roleChannelActionState").textContent, /格式不正确.*当前输入已保留/);
    assert.equal(h.calls.filter(([path]) => path.endsWith("/models/test")).length, 0);
    assert.doesNotMatch(h.byId("routeState").textContent, /模型可用/);
  } finally { h.close(); }
});

test("late model page reads do not replace a newer page", async () => {
  const pending = deferred();
  const calls = [];
  const h = harness("model-chat", ["model-connection.js", "model-local-speech.js", "model.js"], path => { calls.push(path); return pending.promise; });
  try {
    const load = h.win.loadForgeChannels();
    assert.deepEqual(calls, ["/api/llm/channels", "/api/settings", "/api/module01/settings"], "independent reads must start together, not wait serially");
    h.leave();
    h.win.app.innerHTML = "<h2>new page</h2>";
    pending.resolve({ channels: [] });
    await load;
    assert.equal(h.win.app.textContent, "new page");
  } finally { h.close(); }
});

test("a saved channel must read back its edited URL and models before the draft is cleared", async () => {
  const h = modelHarness("model-chat");
  try {
    await h.mount();
    h.input("baseUrl", "https://draft.invalid/v1");
    await h.click("saveRoleChannel");
    assert.match(h.byId("roleChannelActionState").textContent, /已提交.*未能确认最新状态/);
    assert.equal(h.byId("baseUrl").value, "https://draft.invalid/v1");
    assert.ok(h.guardKinds().includes("confirm"));
    assert.equal(h.calls.filter(([path, body]) => path === "/api/llm/channels" && body).length, 1);
    assert.equal(h.byId("roleChannelEditor").querySelector(".testModelConnection").disabled, true);
  } finally { h.close(); }
});

test("automation validates the post-save snapshot before replacing an editable draft", async () => {
  const item = { task_id: "test-task", display_name: "Test task", editable_settings: { timezone_name: "Asia/Hong_Kong" } };
  let updated = false;
  const calls = [];
  const h = harness("automation-system", ["automation.js"], async (path, body) => {
    calls.push([path, body]);
    if (body) { updated = true; return { ok: true }; }
    return { items: [plain(item)], total: 1, page: 1, page_size: 20, module_health: {} };
  });
  try {
    await h.win.loadAutomation();
    h.win.app.querySelector("[data-automation-detail]").onclick();
    const input = h.byId("automationDetail").querySelector("input");
    input.value = "UTC"; input.dispatchEvent(new h.win.Event("input", { bubbles: true }));
    await h.click("saveAutomationSettings");
    assert.equal(updated, true);
    assert.equal(h.byId("automationDetail").querySelector("input"), input);
    assert.equal(input.value, "UTC");
    assert.match(h.byId("automationState").textContent, /已提交.*未能确认最新状态/);
    assert.ok(h.guardKinds().includes("confirm"));
    assert.equal(calls.filter(([, body]) => body).length, 1);
  } finally { h.close(); }
});

test("closing a terminal view retires only its display polling", async () => {
  const h = harness("basic-errors", ["diagnostics.js"], async () => ({ trace_records: [], terminal_lines: [{ line: "first" }, { line: "second" }] }));
  const timers = new Map();
  h.win.setInterval = callback => { const id = timers.size + 1; timers.set(id, callback); return id; };
  h.win.clearInterval = id => timers.delete(id);
  try {
    await h.win.loadTerminal();
    assert.equal(h.byId("terminalBox").textContent, "first\nsecond");
    h.click("auto");
    await tick();
    assert.equal(timers.size, 1);
    h.leave();
    assert.equal(timers.size, 0);
  } finally { h.close(); }
});
