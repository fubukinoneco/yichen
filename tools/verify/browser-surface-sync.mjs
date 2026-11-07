import assert from "node:assert/strict";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { build } from "esbuild";

const root = resolve(import.meta.dirname, "../..");
const require = createRequire(import.meta.url);
const { chromium } = require(
  process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright",
);
const result = await build({
  stdin: {
    resolveDir: root,
    loader: "jsx",
    contents: `
import { createRoot } from 'react-dom/client';
import { BrowserWindowView } from './apps/yichen-desktop-ui/src/components/browser/browser-window-view.tsx';
import { browserRuntime } from './apps/yichen-desktop-ui/src/platform/browser-runtime.ts';
window.__TAURI_INTERNALS__ = { invoke() { throw Error('unexpected native call'); } };
window.isTauri = true;
const desktop = document.querySelector('.desktop-system');
const layer = document.querySelector('.window-layer');
const mode = new URLSearchParams(location.search).get('mode');
layer.dataset.layoutMode = mode === 'editing' ? 'editing' : 'locked';
desktop.dataset.nativeSurfaceBlocked = String(mode === 'blocked');
desktop.dataset.subpageOpen = String(mode === 'subpage');
window.fixture = { occluderReads: 0, surfaceReads: 0, requests: [] };
const readRect = Element.prototype.getBoundingClientRect;
Element.prototype.getBoundingClientRect = function() {
  if (this.hasAttribute('data-measure-occluder')) window.fixture.occluderReads++;
  if (this.classList.contains('browser-window-surface')) window.fixture.surfaceReads++;
  return readRect.call(this);
};
const instanceId = 'browser-0000000000000001';
browserRuntime.snapshot = async () => ({ instances: [{ browser_instance_id: instanceId, current_url: null, title: 'Fixture' }] });
browserRuntime.subscribe = async () => () => {};
browserRuntime.subscribeSurfaceFocus = async () => () => {};
browserRuntime.releaseSurface = async () => ({});
browserRuntime.syncSurface = async (id, session, bounds, opacity, visible, visibleRegions) => {
  window.fixture.requests.push({ id, session, bounds, opacity, visible, visibleRegions });
  return { attached: true, visible: visible && visibleRegions.length > 0 };
};
createRoot(document.getElementById('root')).render(
  <BrowserWindowView browserInstanceId={instanceId} initialUrl={null} windowOpacityPercent={65} />
);
`,
  },
  bundle: true,
  platform: "browser",
  format: "esm",
  jsx: "automatic",
  write: false,
  define: { "process.env.NODE_ENV": '"production"' },
});
const html = `<!doctype html><html><head><style>
.browser-window-surface { width: 400px; height: 300px; }
.desktop-window { position: absolute; left: 100px; top: 80px; }
[data-measure-occluder] { position: absolute; left: 250px; top: 160px; width: 100px; height: 100px; }
</style></head><body>
<div class="desktop-system" data-ui-scale="1"><div class="desktop-underlay">
<div class="window-layer"><div class="desktop-window" data-window-id="owner" data-window-z="1"><div id="root"></div></div>
<div class="desktop-window" data-window-id="higher" data-window-z="2" data-measure-occluder></div></div>
</div></div>
<div class="conversation-floating-layer"><div class="conversation-floating-panel" data-measure-occluder></div></div>
<div class="notification-layer" data-measure-occluder></div>
<script>document.documentElement.dataset.yichenNotificationVisible = 'true';</script>
<script type="module" src="/fixture.js"></script></body></html>`;
const server = createServer((request, response) => {
  const script = request.url === "/fixture.js";
  response.setHeader("Content-Type", script ? "text/javascript" : "text/html");
  response.end(script ? result.outputFiles[0].contents : html);
});
await new Promise((done) => server.listen(0, "127.0.0.1", done));
let browser;
try {
  browser = await chromium.launch({
    headless: true,
    ...(process.env.YICHEN_CHROMIUM_PATH
      ? { executablePath: process.env.YICHEN_CHROMIUM_PATH }
      : {}),
  });
  const page = await browser.newPage();
  page.setDefaultTimeout(10_000);
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  const base = `http://127.0.0.1:${server.address().port}`;
  for (const mode of ["editing", "blocked", "subpage", "normal"]) {
    await page.goto(`${base}/?mode=${mode}`);
    await page.waitForFunction(() => window.fixture?.requests.length > 0);
    const before = await page.evaluate(() => window.fixture);
    const request = before.requests.at(-1);
    assert.equal(
      request.visible,
      true,
      "occlusion must not change visibility intent",
    );
    assert.equal(request.opacity, 65);
    assert.equal(request.bounds.width, 400);
    assert.equal(request.bounds.height, 300);
    assert.ok(before.surfaceReads > 0, "surface bounds must still be measured");
    if (mode === "normal") {
      assert.ok(before.occluderReads > 0);
      assert.ok(request.visibleRegions.length > 0);
    } else {
      assert.deepEqual(request.visibleRegions, []);
      assert.equal(
        before.occluderReads,
        0,
        `${mode} must skip unused occluder reads`,
      );
    }
    await page.evaluate(async () => {
      window.dispatchEvent(new Event("resize"));
      await new Promise(requestAnimationFrame);
      await new Promise(requestAnimationFrame);
    });
    assert.equal(
      await page.evaluate(() => window.fixture.requests.length),
      before.requests.length,
    );
    if (mode !== "normal") {
      await page.evaluate(() => {
        document.querySelector(".window-layer").dataset.layoutMode = "locked";
        const desktop = document.querySelector(".desktop-system");
        desktop.dataset.nativeSurfaceBlocked = "false";
        desktop.dataset.subpageOpen = "false";
      });
      await page.waitForFunction(
        () => window.fixture.requests.at(-1).visibleRegions.length > 0,
      );
      const after = await page.evaluate(() => window.fixture);
      assert.ok(
        after.occluderReads > 0,
        "revealing a surface must recalculate clipping",
      );
      assert.deepEqual(after.requests.at(-1).bounds, request.bounds);
      assert.equal(after.requests.at(-1).visible, true);
      assert.equal(after.requests.at(-1).session, request.session);
    }
  }
  assert.deepEqual(errors, []);
  console.log(
    "Browser surface sync passed: full-occlusion short circuit, normal clipping, reveal, bounds/visibility/session preservation, and unchanged signature deduplication.",
  );
} finally {
  await browser?.close();
  await new Promise((done) => server.close(done));
}
