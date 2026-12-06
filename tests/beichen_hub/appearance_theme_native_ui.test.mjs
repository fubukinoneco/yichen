import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { createRequire } from "node:module";
import test from "node:test";
import vm from "node:vm";
import { build } from "esbuild";

const source = await readFile(new URL("../../core/beichen_hub/native_frontend.py", import.meta.url), "utf8");
const assets = new URL("../../core/beichen_hub/native_ui/", import.meta.url);
const load = name => readFile(new URL(name, assets), "utf8");
const loader = source.split("def _load_page_template()")[1].split("XINGSHI_MODULE2_NATIVE_READ_VIEW_VERSION")[0];
const styleFiles = [...loader.matchAll(/"([a-z0-9-]+\.css)"/g)].map(match => match[1]);
const scriptFiles = [...loader.matchAll(/"([a-z0-9-]+\.js)"/g)].map(match => match[1]);
const styles = (await Promise.all(styleFiles.map(load))).join("\n");
const scripts = (await Promise.all(scriptFiles.map(load))).join("\n");
const template = await load("index.html");
const sourceName = "yichen.desktop.beichen_appearance";

function interpolate(text, replacements) {
  return text.replace(/\{\{([A-Z_]+)\}\}/g, (original, name) => replacements[name] ?? original);
}

const scriptVariables = {
  PATH: "/settings",
  EMBEDDED: "true",
  ASSISTANT_NAME_JSON: '"北辰"',
  ASSISTANT_AVATAR_ATTR_JSON: '""',
};

test("embedded appearance uses the existing stylesheet and script loader", () => {
  assert.equal(styleFiles.at(-1), "appearance-theme.css");
  assert.deepEqual(scriptFiles.slice(-2), ["appearance-theme.js", "bootstrap.js"]);
  assert.equal(styleFiles.filter(name => name === "appearance-theme.css").length, 1);
  assert.equal(styleFiles.filter(name => name === "settings-foundation.css").length, 1);
  assert.ok(styleFiles.indexOf("settings-foundation.css") < styleFiles.indexOf("settings-content.css"));
  assert.ok(scriptFiles.indexOf("settings-primitives.js") < scriptFiles.indexOf("navigation.js"));
  assert.ok(scriptFiles.indexOf("settings-leave.js") > scriptFiles.indexOf("bridges.js"));
  assert.equal(scriptFiles.filter(name => name === "appearance-theme.js").length, 1);
  assert.ok(!template.includes(sourceName), "template stays a resource placeholder, not a second injection path");
  new vm.Script(interpolate(scripts, scriptVariables));
});

test("production settings homepage applies only trusted appearance messages and preserves narrow navigation", {
  skip: !process.env.YICHEN_PLAYWRIGHT_PACKAGE && !process.env.YICHEN_TEST_BROWSER_EXECUTABLE,
  timeout: 60000,
}, async () => {
  const require = createRequire(import.meta.url);
  const { chromium } = require(process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright");
  const parentOrigin = "http://tauri.localhost";
  const childOrigin = "http://127.0.0.1:41247";
  const externalOrigin = "http://localhost:41248";
  const token = "a".repeat(64);
  const frameUrl = `${childOrigin}/settings#access_token=${token}`;
  const csp = [...source.match(/"Content-Security-Policy",\s*((?:"[^"\r\n]*"\s*)+),/)[1].matchAll(/"([^"\r\n]+)"/g)].map(match => match[1]).join("");
  const paletteIds = ["qionghua-white", "cream-mint", "night", "liuli"];
  const main = interpolate(template, {
    NATIVE_UI_STYLES: styles,
    NATIVE_UI_SCRIPTS: interpolate(scripts, scriptVariables) + `
      window.fixtureDocument = Math.random();
      window.fixtureAppearanceMessages = 0;
      window.addEventListener("message", event => {
        if (event.data?.source === ${JSON.stringify(sourceName)}) window.fixtureAppearanceMessages++;
      });`,
    TITLE: "北辰中枢设置", EMBEDDED: "true", ASSISTANT_AVATAR_TAG: "", BRAND: "北辰",
    SURFACE_LABEL: "", NAV_LABEL: "设置", NAVIGATION: '<a href="/settings">设置</a>', FLOATING_CHAT: "",
  });
  const host = await build({
    stdin: {
      loader: "tsx",
      resolveDir: import.meta.dirname,
      contents: `
        import { useEffect, useRef, useState } from "react";
        import { createRoot } from "react-dom/client";
        import { beichenAppearanceOrigin, useBeichenAppearanceSync } from "../../apps/yichen-desktop-ui/src/components/settings/beichen/appearance-sync";
        import { applyColorTheme } from "../../apps/yichen-desktop-ui/src/design/color-themes";
        import { defaultVisualPreferences, resolveGlobalVisualSurfaces } from "../../apps/yichen-desktop-ui/src/design/visual-preferences";
        const frameUrl = ${JSON.stringify(frameUrl)}, childOrigin = ${JSON.stringify(childOrigin)};
        const preferences = id => applyColorTheme(defaultVisualPreferences, id);
        function Host() {
          const frame = useRef(null);
          const [selected, select] = useState(() => preferences("qionghua-white"));
          const [generation, remount] = useState(0);
          const sendAppearance = useBeichenAppearanceSync(frame, frameUrl, selected);
          useEffect(() => {
            window.fixture = {
              select: id => select(preferences(id)),
              colors: id => resolveGlobalVisualSurfaces(preferences(id)),
              toggleMotion: () => select(value => ({ ...value, reduceMotion: !value.reduceMotion })),
              remount: () => remount(value => value + 1),
              origin: beichenAppearanceOrigin,
            };
            const respond = event => {
              const child = frame.current?.contentWindow;
              const request = event.data;
              if (!child || event.source !== child || event.origin !== childOrigin ||
                  request?.source !== "yichen.beichen.settings" || request.action !== "work_mode_read") return;
              child.postMessage({ source: "yichen.desktop.beichen_settings", version: 1, ok: true,
                request_id: request.request_id, result: { target_work_mode_id: 1, persona: { work_modes: [{ mode_id: 1, title: "常规" }] } } }, childOrigin);
            };
            window.addEventListener("message", respond);
            return () => window.removeEventListener("message", respond);
          }, []);
          return <><iframe key={generation} ref={frame} name="settings" src={frameUrl} onLoad={() => {
            frame.current?.contentWindow?.postMessage({ source: "yichen.desktop.beichen_settings", version: 1, ready: true }, childOrigin);
            sendAppearance();
          }} sandbox="allow-scripts allow-same-origin allow-forms allow-modals allow-downloads"/>
          <iframe name="sibling" src="/sibling" /></>;
        }
        createRoot(document.querySelector("#root")).render(<Host/>);
      `,
    },
    jsx: "automatic", bundle: true, write: false, platform: "browser", format: "iife",
    define: { "process.env.NODE_ENV": '"production"' },
  });

  const browser = await chromium.launch({
    headless: true,
    ...(process.env.YICHEN_TEST_BROWSER_EXECUTABLE ? { executablePath: process.env.YICHEN_TEST_BROWSER_EXECUTABLE } : { channel: "msedge" }),
  });
  let releaseRead;
  const heldRead = new Promise(resolve => { releaseRead = resolve; });
  try {
    const context = await browser.newContext({ viewport: { width: 1160, height: 740 } });
    const responses = new Map([
      ["/api/module01/activity", { runtime: { status: "ready", generation: 4, active_runs: 0 } }],
      ["/api/health", { hub: { status: "ready" }, frontend: { status: "ready" } }],
      ["/api/settings", { selected: { channel_id: "fixture", model_id: "fixture-chat" } }],
      ["/api/onebot/settings", { onebot_server: { status: "disabled", connected_clients: 0 } }],
    ]);
    await context.route("**/*", async route => {
      const request = route.request();
      const url = new URL(request.url());
      if (url.origin === childOrigin) {
        if (url.pathname === "/settings") {
          return route.fulfill({ contentType: "text/html", headers: { "Content-Security-Policy": csp }, body: main });
        }
        if (request.method() === "GET" && request.headers()["x-yichen-embed-token"] === token && responses.has(url.pathname)) {
          if (url.pathname === "/api/health") await heldRead;
          return route.fulfill({ json: responses.get(url.pathname) });
        }
        return route.abort();
      }
      if (url.origin === parentOrigin) {
        if (url.pathname === "/bundle.js") return route.fulfill({ contentType: "application/javascript", body: host.outputFiles[0].text });
        if (url.pathname === "/sibling") return route.fulfill({ contentType: "text/html", body: "<title>Sibling</title>" });
        return route.fulfill({ contentType: "text/html", body: '<style>body{margin:0}iframe[name=settings]{display:block;width:100vw;height:100vh;border:0}iframe[name=sibling]{position:absolute;width:1px;height:1px}</style><div id="root"></div><script src="/bundle.js"></script>' });
      }
      if (url.origin === externalOrigin) return route.fulfill({ contentType: "text/html", body: `<iframe name="external" src="${frameUrl}"></iframe>` });
      return route.abort();
    });

    const page = await context.newPage();
    const errors = [];
    page.on("pageerror", error => errors.push(error.message));
    page.on("console", message => { if (/violates.*Content Security Policy|Refused to execute inline script/i.test(message.text())) errors.push(message.text()); });
    await page.goto(parentOrigin);
    const locate = page.frameLocator('iframe[name="settings"]');
    const frame = () => page.frame({ name: "settings" });
    await locate.locator('html[data-yichen-appearance-material="default"]').waitFor();
    assert.equal(await locate.locator("#app").getAttribute("aria-busy"), "true");
    const overview = locate.locator(".v3OverviewPage");
    await overview.locator('.v3StatusCards[aria-busy="true"]').waitFor();
    const health = overview.locator(".v3Fact").filter({ has: locate.getByText("运行状态", { exact: true }) });
    assert.equal(await health.locator("strong").textContent(), "读取中…", "theme sync does not claim health data has arrived");
    releaseRead();
    await overview.locator('.v3StatusCards[aria-busy="false"]').waitFor();
    assert.equal(await health.locator("strong").textContent(), "ready");
    assert.match(await locate.locator(".v3OverviewPage").innerText(), /常规状态/);
    const originalDocument = await frame().evaluate(() => window.fixtureDocument);

    assert.equal(await page.evaluate(url => window.fixture.origin(url), frameUrl), childOrigin);
    for (const url of [null, "https://evil.invalid/settings", frameUrl.replace("127.0.0.1", "localhost"), frameUrl.replace("/settings", "/chat"), frameUrl.replace("#access_token", "#wrong")]) {
      assert.equal(await page.evaluate(value => window.fixture.origin(value), url), null);
    }

    for (const id of paletteIds) {
      const colors = await page.evaluate(value => window.fixture.colors(value), id);
      const expected = { material: id === "liuli" ? "liuli" : "default", scheme: id === "night" ? "dark" : "light",
        content: colors.systemSubpage.color, toolbar: colors.taskbar.color, sidebar: colors.workspace.color,
        ink: `rgb(${[1, 3, 5].map(offset => Number.parseInt(colors.systemSubpage.textColor.slice(offset, offset + 2), 16)).join(", ")})` };
      await page.evaluate(value => window.fixture.select(value), id);
      await frame().waitForFunction(value => {
        const root = document.documentElement;
        return root.dataset.yichenAppearanceMaterial === value.material && root.dataset.yichenAppearanceScheme === value.scheme &&
          root.style.getPropertyValue("--appearance-content") === value.content && root.style.getPropertyValue("--appearance-toolbar") === value.toolbar &&
          root.style.getPropertyValue("--appearance-sidebar") === value.sidebar;
      }, expected);
      const actual = await frame().evaluate(() => {
        const page = document.querySelector(".v3OverviewPage");
        const rail = document.querySelector(".v3Directory");
        const sample = document.createElement("canvas");
        sample.width = sample.height = 1;
        const pixels = sample.getContext("2d", { willReadFrequently: true });
        const channels = color => {
          pixels.fillStyle = color;
          pixels.fillRect(0, 0, 1, 1);
          return [...pixels.getImageData(0, 0, 1, 1).data].slice(0, 3);
        };
        const active = rail.querySelector('a[aria-current="page"]');
        const activeColor = channels(getComputedStyle(active).backgroundColor);
        const sidebar = channels(getComputedStyle(rail).backgroundColor);
        const sidebarInk = channels(getComputedStyle(active).color);
        return { document: window.fixtureDocument, ink: getComputedStyle(page).color,
          pageTop: page.getBoundingClientRect().top, railLeft: rail.getBoundingClientRect().left,
          railBottom: rail.getBoundingClientRect().bottom, height: innerHeight,
          header: document.querySelector("body > header") !== null,
          width: getComputedStyle(document.documentElement).getPropertyValue("--appearance-outline-width").trim(),
          filter: getComputedStyle(document.body).filter, activeColor, sidebar, sidebarInk };
      });
      assert.equal(actual.document, originalDocument);
      assert.equal(actual.ink, expected.ink);
      assert.equal(actual.header, false, "the desktop shell alone owns the top bar");
      assert.ok(actual.pageTop >= 18 && actual.pageTop < 36);
      assert.equal(actual.railLeft, 0);
      assert.equal(actual.railBottom, actual.height);
      assert.equal(actual.width, "0.3px");
      assert.equal(actual.filter, "none");
      if (id !== "liuli") {
        const selected = actual.sidebar.map((color, index) => 0.8 * color + 0.2 * actual.sidebarInk[index]);
        assert.ok(selected.every((color, index) => Math.abs(actual.activeColor[index] - color) <= 1));
        assert.ok(actual.activeColor.every((color, index) => Math.abs(color - actual.sidebar[index]) >= 30));
      }
    }

    const count = () => frame().evaluate(() => window.fixtureAppearanceMessages);
    const before = await count();
    await page.evaluate(() => window.fixture.toggleMotion());
    await page.evaluate(() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done))));
    assert.equal(await count(), before);

    const payload = { source: sourceName, version: 1, material: "default", scheme: "dark",
      colors: { content: "#000000", contentText: "#ffffff", toolbar: "#000000", toolbarText: "#ffffff", sidebar: "#000000", sidebarText: "#ffffff" } };
    const send = (sender, message) => sender.evaluate(({ target, payload }) => {
      window.top.document.querySelector('iframe[name="settings"]').contentWindow.postMessage(payload, target);
    }, { target: childOrigin, payload: message });
    let nextCount = before + 1;
    await send(page.frame({ name: "sibling" }), payload);
    await frame().waitForFunction(value => window.fixtureAppearanceMessages === value, nextCount);
    assert.equal(await locate.locator("html").getAttribute("data-yichen-appearance-material"), "liuli");
    for (const malformed of [
      { ...payload, version: 2 }, { ...payload, scheme: "auto" }, { ...payload, material: "glass" },
      { ...payload, colors: { ...payload.colors, content: "url(https://evil.invalid)" } },
      { ...payload, colors: { ...payload.colors, extra: "#ffffff" } },
    ]) {
      await send(page, malformed);
      await frame().waitForFunction(value => window.fixtureAppearanceMessages === value, ++nextCount);
      assert.equal(await locate.locator("html").getAttribute("data-yichen-appearance-material"), "liuli");
    }

    const external = await context.newPage();
    await external.goto(externalOrigin);
    const externalFrame = external.frame({ name: "external" });
    await externalFrame.waitForFunction(() => typeof window.fixtureAppearanceMessages === "number");
    await external.evaluate(({ target, payload }) => document.querySelector("iframe").contentWindow.postMessage(payload, target), { target: childOrigin, payload });
    await externalFrame.waitForFunction(() => window.fixtureAppearanceMessages === 1);
    assert.equal(await externalFrame.locator("html").getAttribute("data-yichen-appearance-material"), null);
    await external.close();

    await page.setViewportSize({ width: 480, height: 240 });
    const toggle = locate.locator(".v3DirectoryToggle");
    await toggle.click();
    const toggleTop = (await toggle.boundingBox()).y;
    await locate.getByRole("link", { name: "运行中断与报错日志" }).scrollIntoViewIfNeeded();
    assert.ok(await locate.locator(".v3DirectoryItems").evaluate(element => element.scrollTop) > 0);
    assert.equal((await toggle.boundingBox()).y, toggleTop);
    await toggle.click();
    assert.equal(await toggle.getAttribute("aria-expanded"), "false");
    await locate.locator(".v3PageContent").evaluate(element => { element.scrollTop = 80; });
    assert.ok(await locate.locator(".v3PageContent").evaluate(element => element.scrollTop) > 0);
    assert.equal(await frame().evaluate(() => window.scrollY), 0);

    const previous = frame();
    const detached = page.waitForEvent("framedetached", { predicate: value => value === previous });
    await page.evaluate(() => window.fixture.remount());
    await detached;
    await locate.locator('html[data-yichen-appearance-material="liuli"] .v3OverviewPage').waitFor({ state: "visible" });
    assert.notEqual(await frame().evaluate(() => window.fixtureDocument), originalDocument);
    assert.deepEqual(errors, []);
  } finally {
    releaseRead();
    await browser.close();
  }
});
