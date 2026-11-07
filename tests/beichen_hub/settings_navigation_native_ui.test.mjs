import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import test from "node:test";

const { JSDOM, VirtualConsole } = createRequire(import.meta.url)("jsdom");
const root = new URL("../../core/beichen_hub/native_ui/", import.meta.url);
const sources = Object.fromEntries(["shared.js", "navigation.js", "pagination.js", "bootstrap.js"].map(name => [name, readFileSync(new URL(name, root), "utf8")]));
const tick = () => new Promise(resolve => setTimeout(resolve, 0));

async function fixture() {
  const browserErrors = [];
  const console = new VirtualConsole();
  console.on("jsdomError", error => browserErrors.push(error.message));
  const dom = new JSDOM("<body><header><nav></nav></header><main><div id='app'></div></main></body>", {
    runScripts: "outside-only", url: "http://127.0.0.1:8765/settings?v3=basic-status#access_token=fixture-token", virtualConsole: console,
  });
  const { window } = dom;
  const state = { requests: [], hold: new Map(), failures: new Set(), responses: new Map(), browserErrors, timers: new Set() };
  const setInterval = window.setInterval.bind(window), clearInterval = window.clearInterval.bind(window);
  window.setInterval = (...args) => { const id = setInterval(...args); state.timers.add(id); return id; };
  window.clearInterval = id => { state.timers.delete(id); clearInterval(id); };
  window.confirm = () => true;
  window.fetch = async (url, options) => {
    const request = { url, options, aborted: false };
    state.requests.push(request);
    options.signal?.addEventListener("abort", () => { request.aborted = true; });
    if (state.hold.has(url)) await new Promise(resolve => { state.hold.set(url, resolve); });
    return { ok: !state.failures.has(url), json: async () => state.failures.has(url) ? { error: "fixture.unavailable", message: "owner is not ready" } : state.responses.get(url) || { route: url } };
  };
  let shared = sources["shared.js"];
  for (const [key, value] of Object.entries({ PATH: "/settings", EMBEDDED: "true", ASSISTANT_NAME_JSON: '"Fixture"', ASSISTANT_AVATAR_ATTR_JSON: '""' })) shared = shared.replaceAll(`{{${key}}}`, value);
  const loaders = `
    window.fixtureLoads = [];
    async function fixtureLoader() {
      const view = v3View, scope = captureSettingsView();
      window.fixtureLoads.push(view);
      await api('/fixture/' + view);
      if (!scope.isCurrent()) return;
      app.innerHTML = '<div class="pageShell"><header class="pageIntro"><h2>' + escapeHtml(view) + '</h2>' + refreshToolbarMarkup() + '</header></div>';
      createRefreshController({refresh: fixtureLoader}).bind(app);
    }
    for (const name of ['loadStatusOverview','loadDebugControls','loadErrorLog','loadPersonaV3','loadForgeChannels','loadSearchChannels','loadExternalFrameworkV3','loadQQV3','loadAutomation']) window[name] = fixtureLoader;
    window.initFloatingChat = () => {throw Error('embedded settings must not create floating chat')};
    window.navigationProbe = {go: navigateSettingsView, api, renderPager, waitFloatingResponse, scope: captureSettingsView, context: currentPageContext, current: () => v3View, cleanups: () => settingsView.cleanups.size};
  `;
  window.eval([shared, sources["navigation.js"], sources["pagination.js"], loaders, sources["bootstrap.js"]].join("\n"));
  await tick();
  return { dom, window, state, probe: window.navigationProbe, close: () => dom.window.close() };
}

test("settings navigation retains shell nodes, request token and page context", async () => {
  const f = await fixture();
  try {
    const { document } = f.window;
    const nav = document.querySelector("body>header nav"), directory = document.querySelector(".v3Directory"), items = document.querySelector(".v3DirectoryItems");
    const topItems = [...nav.querySelectorAll("a")], content = document.getElementById("app");
    for (const route of ["model-chat", "qq-connection", "persona-runtime", "basic-status"]) {
      await f.probe.go(route);
      assert.equal(document.querySelector("body>header nav"), nav);
      assert.equal(document.querySelector(".v3Directory"), directory);
      assert.equal(document.querySelector(".v3DirectoryItems"), items);
      assert.equal(document.getElementById("app"), content);
      assert.deepEqual([...nav.querySelectorAll("a")], topItems);
      assert.equal(document.querySelector(".v3Directory a.active").dataset.settingsView, route);
      assert.equal(f.probe.context().page_path, new URL(f.window.location.href).pathname);
      assert.match(f.window.location.hash, /access_token=fixture-token/);
    }
    assert.ok(f.state.requests.every(r => r.options.headers["X-Yichen-Embed-Token"] === "fixture-token"));
    assert.equal(f.state.browserErrors.length, 0);
  } finally { f.close(); }
});

test("view cleanup stops display timers without accumulating subscriptions", async () => {
  const f = await fixture();
  try {
    for (let round = 0; round < 6; round++) {
      const checkbox = f.window.document.querySelector("[data-auto-refresh]");
      checkbox.checked = true;
      checkbox.onchange();
      assert.equal(f.state.timers.size, 1);
      assert.equal(f.probe.cleanups(), 1);
      await f.probe.go(round % 2 ? "basic-status" : "model-chat");
      assert.ok(f.state.timers.size <= 1, "a previously enabled route may resume only its own single timer");
      assert.equal(f.probe.cleanups(), 1);
    }
  } finally { f.close(); }
});

test("late GET results cannot replace the new page or its loading state", async () => {
  const f = await fixture();
  try {
    f.state.hold.set("/fixture/model-chat", null);
    const oldPage = f.probe.go("model-chat");
    await tick();
    await f.probe.go("qq-connection");
    const oldRequest = f.state.requests.find(r => r.url === "/fixture/model-chat");
    assert.equal(oldRequest.aborted, true);
    f.state.hold.get("/fixture/model-chat")();
    await oldPage;
    assert.equal(f.window.document.querySelector("#app h2").textContent, "qq-connection");
    assert.equal(f.window.document.getElementById("app").hasAttribute("aria-busy"), false);
    assert.equal(f.window.document.querySelector("[data-settings-retry]"), null);
  } finally { f.close(); }
});

test("pending writes block navigation and are not aborted", async () => {
  const f = await fixture();
  try {
    f.state.hold.set("/fixture/write", null);
    const writing = f.probe.api("/fixture/write", { method: "POST", body: "{}" });
    assert.equal(await f.probe.go("model-chat"), false);
    assert.equal(f.probe.current(), "basic-status");
    assert.match(f.window.document.getElementById("settingsNavigationNotice").textContent, /请求尚未完成/);
    const request = f.state.requests.find(r => r.url === "/fixture/write");
    assert.equal(request.options.signal, undefined);
    assert.equal(request.aborted, false);
    f.state.hold.get("/fixture/write")();
    await writing;
    assert.equal(await f.probe.go("model-chat"), true);
  } finally { f.close(); }
});

test("persistent floating response polling and acknowledgement survive page navigation", async () => {
  const f = await fixture();
  try {
    const endpoint = "/api/responses?consumer_id=native-floating-ui-run-persistent&limit=10&run_id=run-persistent";
    f.state.hold.set(endpoint, null);
    f.state.responses.set(endpoint, { deliveries: [{ response: { response_id: "response-one", items: [{ text: "kept response" }] }, lease_id: "lease-one" }] });
    const lines = [];
    const waiting = f.probe.waitFloatingResponse("run-persistent", (...line) => lines.push(line));
    for (let turn = 0; typeof f.state.hold.get(endpoint) !== "function"; turn++) {
      assert.ok(turn < 100, "poll must begin within its existing bounded interval");
      await new Promise(resolve => setTimeout(resolve, 10));
    }
    const polling = f.state.requests.find(request => request.url === endpoint);
    await f.probe.go("model-chat");
    assert.equal(polling.aborted, false);
    assert.equal(polling.options.settingsViewOwned, undefined, "the local scope option must not reach fetch");
    f.state.hold.get(endpoint)();
    await waiting;
    assert.equal(lines.length, 1);
    assert.equal(lines[0][1], "kept response");
    assert.equal(f.state.requests.filter(request => request.url === "/api/responses/ack").length, 1);
    assert.equal(f.probe.current(), "model-chat");
  } finally { f.close(); }
});

test("owner guards protect drafts and background uploads without running cleanup", async () => {
  const f = await fixture();
  try {
    let cleaned = 0;
    const scope = f.probe.scope();
    scope.onCleanup(() => cleaned++);
    const removeBlock = scope.onBeforeLeave(() => ({ kind: "block", message: "权重仍在上传" }));
    assert.equal(await f.probe.go("model-chat"), false);
    assert.equal(cleaned, 0);
    removeBlock();
    scope.onBeforeLeave(() => ({ kind: "confirm", message: "未保存修改" }));
    f.window.confirm = () => false;
    assert.equal(await f.probe.go("model-chat"), false);
    assert.equal(cleaned, 0);
    f.window.confirm = () => true;
    assert.equal(await f.probe.go("model-chat"), true);
    assert.equal(cleaned, 1);
    assert.equal(scope.isCurrent(), false);
  } finally { f.close(); }
});

test("readiness failure has explicit retry and retry reuses the shared shell", async () => {
  const f = await fixture();
  try {
    const directory = f.window.document.querySelector(".v3Directory");
    f.state.failures.add("/fixture/model-chat");
    await f.probe.go("model-chat");
    assert.match(f.window.document.getElementById("app").textContent, /owner is not ready/);
    const retry = f.window.document.querySelector("[data-settings-retry]");
    assert.ok(retry);
    f.state.failures.clear();
    await retry.onclick();
    await tick();
    assert.equal(f.window.document.querySelector("#app h2").textContent, "model-chat");
    assert.equal(f.window.document.querySelector(".v3Directory"), directory);
  } finally { f.close(); }
});

test("complex business views keep the established document navigation", async () => {
  const f = await fixture();
  try {
    await f.probe.go("sequence-canvas");
    assert.equal(f.probe.current(), "basic-status");
    assert.equal(f.window.fixtureLoads.length, 1);
    assert.ok(f.state.browserErrors.some(message => message.includes("navigation")));
  } finally { f.close(); }
});

test("single-channel pagination can hide without losing multi-channel controls", async () => {
  const f = await fixture();
  try {
    const host = f.window.document.createElement("div"), page = { page: 1, pageSize: 20 };
    f.window.document.body.append(host);
    f.probe.renderPager(host, page, 1, () => {}, { label: "渠道", hideSingleItem: true });
    assert.equal(host.hidden, true);
    assert.equal(host.childElementCount, 0);
    f.probe.renderPager(host, page, 21, () => {}, { label: "渠道", hideSingleItem: true });
    assert.equal(host.hidden, false);
    assert.ok(host.querySelector("[data-page-size]"));
    assert.equal(host.querySelector("[data-page-next]").disabled, false);
    f.probe.renderPager(host, page, 1, () => {});
    assert.equal(host.hidden, false, "default pagination behavior must remain compatible");
    assert.ok(host.querySelector("[data-page-size]"));
  } finally { f.close(); }
});

test("real navigation links and browser history retain the guarded draft entry", async () => {
  const f = await fixture();
  try {
    f.window.document.querySelector('[data-settings-view="model-chat"]').click();
    await tick();
    assert.equal(f.probe.current(), "model-chat");
    assert.equal(f.state.browserErrors.length, 0, "the link must not trigger document navigation");
    const removeGuard = f.probe.scope().onBeforeLeave(() => ({ kind: "block", message: "正在保存" }));
    f.window.history.back();
    for (let turn = 0; f.window.location.search !== "?v3=model-chat" || turn === 0; turn++) {
      assert.ok(turn < 30, "blocked back must restore the existing current entry");
      await new Promise(resolve => setTimeout(resolve, 10));
    }
    assert.equal(f.probe.current(), "model-chat");
    removeGuard();
    f.window.history.back();
    for (let turn = 0; f.probe.current() !== "basic-status"; turn++) {
      assert.ok(turn < 30, "the original back entry must survive a blocked attempt");
      await new Promise(resolve => setTimeout(resolve, 10));
    }
    assert.equal(f.window.document.querySelector("#app h2").textContent, "basic-status");
    f.window.history.forward();
    for (let turn = 0; f.probe.current() !== "model-chat"; turn++) {
      assert.ok(turn < 30);
      await new Promise(resolve => setTimeout(resolve, 10));
    }
    assert.equal(f.window.document.querySelector("#app h2").textContent, "model-chat");
  } finally { f.close(); }
});
