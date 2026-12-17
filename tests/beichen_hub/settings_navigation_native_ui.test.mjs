import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import test from "node:test";
import { pathToFileURL } from "node:url";

const { JSDOM, VirtualConsole } = createRequire(import.meta.url)("jsdom");
const root = new URL("../../core/beichen_hub/native_ui/", import.meta.url);
const sources = Object.fromEntries(["shared.js", "settings-primitives.js", "navigation.js", "pagination.js", "bootstrap.js"].map(name => [name, readFileSync(new URL(name, root), "utf8")]));
const tick = () => new Promise(resolve => setTimeout(resolve, 0));
const fixtureUrl = "https://native-settings.invalid/settings?v3=basic-status#access_token=fixture-token";
const fixtureMarkup = "<!doctype html><body data-embedded='true'><header><div class='appHeaderInner'><nav></nav></div></header><main><div id='app'></div></main></body>";
const fixtureScript = (() => {
  let shared = sources["shared.js"];
  for (const [key, value] of Object.entries({ PATH: "/settings", EMBEDDED: "true", ASSISTANT_NAME_JSON: '"Fixture"', ASSISTANT_AVATAR_ATTR_JSON: '""' })) shared = shared.replaceAll(`{{${key}}}`, value);
  const loaders = `
    window.fixtureLoads = [];
    function mountFixturePage(view) {
      app.innerHTML = '<div class="pageShell"><header class="pageIntro"><h2>' + escapeHtml(view) + '</h2>' + refreshToolbarMarkup() + '</header></div>';
    }
    async function fixtureLoader() {
      const view = v3View, scope = captureSettingsView();
      window.fixtureLoads.push(view);
      const eager = view === 'basic-debug';
      if (eager) mountFixturePage(view);
      await api('/fixture/' + view);
      if (!scope.isCurrent()) return;
      if (!eager) mountFixturePage(view);
      createRefreshController({refresh: fixtureLoader}).bind(app);
    }
    for (const name of ['loadStatusOverview','loadDebugControls','loadErrorLog','loadPersonaV3','loadForgeChannels','loadSearchChannels','loadExternalCliSettings','loadExternalFrameworkV3','loadQQV3','loadAutomation']) window[name] = fixtureLoader;
    window.initFloatingChat = () => {throw Error('embedded settings must not create floating chat')};
    window.navigationProbe = {go: navigateSettingsView, api, renderPager, waitFloatingResponse, scope: captureSettingsView, context: currentPageContext, current: () => v3View, cleanups: () => settingsView.cleanups.size};
  `;
  return [shared, sources["settings-primitives.js"], sources["navigation.js"], sources["pagination.js"], loaders, sources["bootstrap.js"]].join("\n");
})();

async function fixture() {
  const browserErrors = [];
  const console = new VirtualConsole();
  console.on("jsdomError", error => browserErrors.push(error.message));
  const dom = new JSDOM(fixtureMarkup, {
    runScripts: "outside-only", url: fixtureUrl, virtualConsole: console,
  });
  const { window } = dom;
  const state = { requests: [], hold: new Map(), failures: new Set(), aborts: new Set(), responses: new Map(), browserErrors, timers: new Set() };
  const setInterval = window.setInterval.bind(window), clearInterval = window.clearInterval.bind(window);
  window.setInterval = (...args) => { const id = setInterval(...args); state.timers.add(id); return id; };
  window.clearInterval = id => { state.timers.delete(id); clearInterval(id); };
  window.confirm = () => true;
  window.fetch = async (url, options) => {
    const request = { url, options, aborted: false };
    state.requests.push(request);
    options.signal?.addEventListener("abort", () => { request.aborted = true; });
    if (state.hold.has(url)) await new Promise(resolve => { state.hold.set(url, resolve); });
    if (state.aborts.has(url)) throw new window.DOMException("fixture read aborted", "AbortError");
    return { ok: !state.failures.has(url), json: async () => state.failures.has(url) ? { error: "fixture.unavailable", message: "owner is not ready" } : state.responses.get(url) || { route: url } };
  };
  window.eval(fixtureScript);
  await tick();
  return { dom, window, state, probe: window.navigationProbe, close: () => dom.window.close() };
}

test("settings navigation retains shell nodes, request token and page context", async () => {
  const f = await fixture();
  try {
    const { document } = f.window;
    const directory = document.querySelector(".settings-sidebar"), items = document.querySelector(".settings-nav");
    const links = [...items.querySelectorAll("a")], content = document.getElementById("app");
    assert.equal(document.querySelector("body > header"), null);
    assert.equal(items.querySelectorAll(":scope > details").length, 6);
    assert.equal(links.filter(link => link.dataset.settingsView === "model-external-cli").length, 1);
    for (const route of ["model-chat", "model-image_generation", "model-video_generation", "model-ocr", "model-external-cli", "qq-connection", "persona-runtime", "basic-status"]) {
      await f.probe.go(route);
      assert.equal(document.querySelector(".v3Directory"), directory);
      assert.equal(document.querySelector(".v3DirectoryItems"), items);
      assert.equal(document.getElementById("app"), content);
      assert.deepEqual([...items.querySelectorAll("a")], links);
      assert.equal(document.querySelector('.settings-nav a[aria-current="page"]').dataset.settingsView, route);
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

test("a delayed route keeps only inert outgoing layout until one content replacement", async () => {
  const f = await fixture();
  try {
    const app = f.window.document.getElementById("app"), previous = app.firstElementChild;
    const loading = f.window.document.querySelector(".settingsNavigationLoading");
    const credential = f.window.document.createElement("input");
    credential.type = "password";
    credential.value = "fixture-password";
    previous.append(credential);
    const auto = previous.querySelector("[data-auto-refresh]");
    auto.checked = true;
    auto.onchange();
    assert.equal(f.state.timers.size, 1);
    const scope = f.probe.scope();
    const mutations = [];
    const observer = new f.window.MutationObserver(records => mutations.push(...records));
    observer.observe(app, { childList: true });
    f.state.hold.set("/fixture/model-chat", null);
    const navigation = f.probe.go("model-chat");
    await tick();
    assert.equal(app.firstElementChild, previous);
    assert.equal(previous.hasAttribute("inert"), true);
    assert.equal(credential.value, "");
    assert.equal(scope.isCurrent(), false);
    assert.equal(f.state.timers.size, 0);
    assert.equal(mutations.length, 0);
    assert.equal(app.contains(loading), false);
    assert.match(loading.textContent, /正在读取/);
    assert.equal(app.getAttribute("aria-busy"), "true");
    f.state.hold.get("/fixture/model-chat")();
    await navigation;
    assert.equal(mutations.length, 1);
    assert.equal(previous.isConnected, false);
    assert.equal(app.querySelector("h2").textContent, "model-chat");
    assert.equal(app.firstElementChild.hasAttribute("inert"), false);
    assert.equal(app.hasAttribute("aria-busy"), false);
    assert.equal(loading.textContent, "");
    observer.disconnect();
  } finally { f.close(); }
});

test("a loader that mounts first does not inherit the outgoing inert state", async () => {
  const f = await fixture();
  try {
    const app = f.window.document.getElementById("app"), previous = app.firstElementChild;
    f.state.hold.set("/fixture/basic-debug", null);
    const navigation = f.probe.go("basic-debug");
    await tick();
    assert.equal(previous.isConnected, false);
    assert.equal(app.querySelector("h2").textContent, "basic-debug");
    assert.equal(app.firstElementChild.closest("[inert]"), null);
    assert.equal(app.getAttribute("aria-busy"), "true");
    f.state.hold.get("/fixture/basic-debug")();
    await navigation;
    assert.equal(app.hasAttribute("aria-busy"), false);
  } finally { f.close(); }
});

test("late GET results cannot replace the new page or its loading state", async () => {
  const f = await fixture();
  try {
    f.state.hold.set("/fixture/model-chat", null);
    const oldPage = f.probe.go("model-chat");
    f.state.hold.set("/fixture/qq-connection", null);
    const newPage = f.probe.go("qq-connection");
    const oldRequest = f.state.requests.find(r => r.url === "/fixture/model-chat");
    assert.equal(oldRequest.aborted, true);
    f.state.hold.get("/fixture/model-chat")();
    await oldPage;
    const app = f.window.document.getElementById("app"), loading = f.window.document.querySelector(".settingsNavigationLoading");
    assert.equal(app.querySelector("h2").textContent, "basic-status");
    assert.equal(app.getAttribute("aria-busy"), "true");
    assert.match(loading.textContent, /正在读取/);
    f.state.hold.get("/fixture/qq-connection")();
    await newPage;
    assert.equal(app.querySelector("h2").textContent, "qq-connection");
    assert.equal(app.hasAttribute("aria-busy"), false);
    assert.equal(loading.textContent, "");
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

test("a read aborted in the current route replaces retired content with explicit retry", async () => {
  const f = await fixture();
  try {
    const app = f.window.document.getElementById("app"), previous = app.firstElementChild;
    f.state.aborts.add("/fixture/model-chat");
    await f.probe.go("model-chat");
    assert.equal(previous.isConnected, false);
    assert.ok(app.querySelector("[data-settings-retry]"));
    assert.equal(app.hasAttribute("aria-busy"), false);
    assert.equal(f.window.document.querySelector(".settingsNavigationLoading").textContent, "");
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

const playwrightPackageRoot = process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT;
test("the browser retains layout and blocks interaction during a delayed settings transition", {
  skip: !playwrightPackageRoot,
  timeout: 30_000,
}, async () => {
  const { chromium } = await import(pathToFileURL(playwrightPackageRoot + "/index.mjs").href);
  const browser = await chromium.launch({ headless: true, executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH });
  const style = ["shell.css", "components.css", "v3.css", "settings-foundation.css", "settings-content.css"]
    .map(name => readFileSync(new URL(name, root), "utf8")).join("\n");
  try {
    for (const viewport of [{ width: 1280, height: 800 }, { width: 760, height: 680 }]) {
      const page = await browser.newPage({ viewport });
      const errors = [];
      let release;
      const heldRead = new Promise(resolve => { release = resolve; });
      page.on("pageerror", error => errors.push(error.message));
      try {
        await page.route("**/*", async route => {
          const url = new URL(route.request().url());
          if (url.origin !== new URL(fixtureUrl).origin) return route.abort();
          if (url.pathname === "/settings") return route.fulfill({ contentType: "text/html", body: fixtureMarkup });
          if (url.pathname === "/fixture/model-chat") await heldRead;
          if (url.pathname === "/fixture/model-vision")
            return route.fulfill({ status: 503, json: { error: "fixture.unavailable", message: "owner is not ready" } });
          if (url.pathname.startsWith("/fixture/")) return route.fulfill({ json: {} });
          return route.abort();
        });
        await page.goto(fixtureUrl);
        await page.addStyleTag({ content: style });
        await page.addScriptTag({ content: fixtureScript });
        await page.locator("#app h2").waitFor();
        const before = await page.evaluate(() => {
          const outgoing = document.querySelector("#app > .pageShell");
          outgoing.style.minHeight = "1100px";
          outgoing.insertAdjacentHTML("beforeend", '<button id="fixture-action">Fixture action</button><dialog id="fixture-dialog"><input type="password" id="fixture-credential"></dialog>');
          const action = document.querySelector("#fixture-action"), dialog = document.querySelector("#fixture-dialog");
          action.focus();
          dialog.showModal();
          document.querySelector("#fixture-credential").value = "fixture-only";
          window.previousSettingsContent = outgoing;
          return {
            appHeight: document.querySelector("#app").getBoundingClientRect().height,
            headerCount: document.querySelectorAll("body>header").length,
            scrollHeight: document.scrollingElement.scrollHeight,
          };
        });
        await page.evaluate(() => { void window.navigationProbe.go("model-chat"); });
        const during = await page.evaluate(() => {
          const app = document.querySelector("#app"), previous = window.previousSettingsContent;
          const action = document.querySelector("#fixture-action");
          const loading = document.querySelector(".settingsNavigationLoading");
          const rect = action.getBoundingClientRect();
          const pointerTarget = document.elementFromPoint(rect.left + rect.width / 2, rect.top + rect.height / 2);
          action.focus();
          return {
            appHeight: app.getBoundingClientRect().height,
            headerCount: document.querySelectorAll("body>header").length,
            scrollHeight: document.scrollingElement.scrollHeight,
            contentRetained: app.firstElementChild === previous && previous.inert,
            pointerBlocked: pointerTarget !== null && !previous.contains(pointerTarget),
            focusBlocked: !previous.contains(document.activeElement),
            credentialCleared: document.querySelector("#fixture-credential").value === "",
            dialogClosed: !document.querySelector("#fixture-dialog").open,
            loadingOutOfFlow: getComputedStyle(loading).position === "absolute",
            loading: loading.textContent,
          };
        });
        assert.deepEqual(
          { appHeight: during.appHeight, headerCount: during.headerCount, scrollHeight: during.scrollHeight },
          before,
        );
        for (const check of ["contentRetained", "pointerBlocked", "focusBlocked", "credentialCleared", "dialogClosed", "loadingOutOfFlow"])
          assert.equal(during[check], true, check + " at width " + viewport.width);
        assert.match(during.loading, /正在读取/);
        release();
        await page.waitForFunction(() => document.querySelector("#app h2")?.textContent === "model-chat"
          && !document.querySelector("#app").hasAttribute("aria-busy"));
        assert.equal(await page.locator("#app [inert]").count(), 0);
        assert.equal(await page.locator(".settingsNavigationLoading").textContent(), "");
        assert.equal(await page.evaluate(() => window.previousSettingsContent.isConnected), false);
        await page.evaluate(() => window.navigationProbe.go("model-vision"));
        assert.match(await page.locator("#app [role=alert]").textContent(), /owner is not ready/);
        assert.equal(await page.locator("#app [data-settings-retry]").isVisible(), true);
        assert.equal(await page.locator("#app [inert]").count(), 0);
        assert.equal(await page.locator(".settingsNavigationLoading").textContent(), "");
        assert.deepEqual(errors, []);
      } finally {
        release();
        await page.close();
      }
    }
  } finally {
    await browser.close();
  }
});
