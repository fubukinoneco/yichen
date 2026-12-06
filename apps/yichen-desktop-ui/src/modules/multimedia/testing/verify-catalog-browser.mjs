import assert from "node:assert/strict";
import { build } from "esbuild";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "../../../../../..");
const output = resolve(root, `.validation/multimedia-mainline-20261026/catalog-browser-${process.argv.includes("--confirmation") ? "a02" : "a01"}`);
await mkdir(output, { recursive: true });
const { chromium } = createRequire(import.meta.url)(process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT ?? "playwright");
const bundle = await build({ absWorkingDir: root, entryPoints: ["apps/yichen-desktop-ui/tests/browser/multimedia-entry.tsx"],
  outfile: resolve(output, "fixture.js"), bundle: true, write: false, format: "esm", jsx: "automatic", target: "es2022", logLevel: "warning" });
const files = new Map(bundle.outputFiles.map(file => [file.path.split(/[\\/]/).at(-1), file.contents]));
const server = createServer(async (request, response) => {
  try {
    const pathname = new URL(request.url, "http://localhost").pathname;
    if (pathname === "/") {
      response.setHeader("Content-Type", "text/html; charset=utf-8");
      response.end('<!doctype html><meta name="viewport" content="width=device-width,initial-scale=1"><link rel="icon" href="data:,"><link rel="stylesheet" href="/fixture.css"><style>html,body,#root{margin:0;width:100%;height:100%;overflow:hidden}</style><div id="root"></div><script type="module" src="/fixture.js"></script>');
    } else if (files.has(pathname.slice(1))) {
      response.setHeader("Content-Type", pathname.endsWith("css") ? "text/css" : "text/javascript");
      response.end(files.get(pathname.slice(1)));
    } else if (["/assets/audio.wav", "/assets/landscape.mp4"].includes(pathname)) {
      response.setHeader("Content-Type", pathname.endsWith("wav") ? "audio/wav" : "video/mp4");
      response.end(await readFile(resolve(root, "apps/yichen-desktop-ui/tests/fixtures/multimedia", pathname.split("/").at(-1))));
    } else { response.writeHead(404); response.end(); }
  } catch { response.writeHead(500); response.end(); }
});
await new Promise(done => server.listen(0, "127.0.0.1", done));
const evidence = { startedAt: new Date().toISOString(), scope: "real Chrome catalog UI with isolated read-only native-port fixtures; not native authorization E2E", cases: [], errors: [] };
let browser;
try {
  browser = await chromium.launch({ headless: true, executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH,
    args: ["--autoplay-policy=no-user-gesture-required"] });
  const page = await browser.newPage({ viewport: { width: 900, height: 700 } });
  page.on("pageerror", error => evidence.errors.push(error.message));
  await page.goto(`http://127.0.0.1:${server.address().port}/?catalog=1`);
  await page.evaluate(() => window.multimediaVerification.ready);
  await page.evaluate(async () => {
    const api = window.multimediaVerification;
    await api.play("landscape");
    await api.runtime.module.togglePlay(api.runtime.module.snapshot().activeInstanceId);
    api.runtime.module.seek(api.runtime.module.snapshot().activeInstanceId, .5);
    window.catalogOriginalPlayer = api.metrics().players[0];
    window.catalogOriginalElement = api.players.get(api.runtime.module.snapshot().activeInstanceId).element;
  });
  const settle = () => page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  async function measure(name) {
    await settle();
    const bounds = await page.locator(".mm-browser-page").evaluate(element => {
      const box = element.getBoundingClientRect();
      const visible = node => { const rect = node.getBoundingClientRect(); return rect.width > 0 && rect.height > 0; };
      const controls = [...element.querySelectorAll(".mm-browser-header button,.mm-browser-header nav,.mm-catalog-filters > *,.mm-browser-search")]
        .filter(visible).map(node => ({ label: node.getAttribute("aria-label") || node.tagName, rect: node.getBoundingClientRect() }));
      const outside = controls.filter(({ rect }) => rect.left < box.left - 1 || rect.right > box.right + 1 || rect.top < box.top - 1 || rect.bottom > box.bottom + 1)
        .map(({ label }) => label);
      const filters = [...element.querySelectorAll(".mm-catalog-filters > *")].filter(visible).map(node => node.getBoundingClientRect());
      let overlappingFilters = 0;
      for (let index = 0; index < filters.length; index += 1) for (const other of filters.slice(index + 1)) {
        const own = filters[index];
        if (Math.min(own.right, other.right) - Math.max(own.left, other.left) > 1 &&
          Math.min(own.bottom, other.bottom) - Math.max(own.top, other.top) > 1) overlappingFilters += 1;
      }
      const list = element.querySelector(".mm-browser-list").getBoundingClientRect();
      return { width: box.width, height: box.height, listHeight: list.height, outside, overlappingFilters,
        documentFits: document.documentElement.scrollWidth <= innerWidth + 1 && document.documentElement.scrollHeight <= innerHeight + 1,
        visibleRows: element.querySelectorAll(".mm-entry-row").length,
        backEnabled: !element.querySelector('button[aria-label="返回播放器"]').disabled };
    });
    assert.equal(bounds.documentFits, true, `${name}: document bounds`);
    assert.deepEqual(bounds.outside, [], `${name}: fixed controls stay inside the view`);
    assert.equal(bounds.overlappingFilters, 0, `${name}: filter controls do not overlap`);
    assert.ok(bounds.listHeight >= 28, `${name}: nonzero scrollable list`);
    assert.equal(bounds.backEnabled, true);
    await page.screenshot({ path: resolve(output, `catalog-${name}-20261026.png`) });
    evidence.cases.push({ name, bounds });
  }
  for (const [mode, width, height] of [["audio", 360, 160], ["compact", 360, 340], ["study", 640, 360], ["page", 390, 700]]) {
    await page.setViewportSize({ width, height });
    await page.evaluate(async mode => {
      const api = window.multimediaVerification;
      await api.catalog.getSnapshot().filters.selectSource("local");
      api.render(mode);
    }, mode);
    await page.waitForFunction(mode => document.querySelector(".mm-app")?.dataset.displayMode === mode, mode);
    await page.locator('button[aria-label="资源目录"]').click();
    await page.waitForFunction(() => !window.multimediaVerification.catalog.getSnapshot().loading && document.querySelectorAll(".mm-browser-page .mm-entry-row").length === 3);
    await measure(`${mode}-local`);
    if (mode === "audio") {
      await page.getByRole("button", { name: "外部", exact: true }).click();
      await page.waitForFunction(() => !window.multimediaVerification.catalog.getSnapshot().loading && window.multimediaVerification.catalog.getSnapshot().filters.source === "external");
      assert.equal(await page.locator('button[aria-label="下一页资源"]').isEnabled(), true);
      assert.equal(await page.locator(".mm-browser-page .mm-entry-row").count(), 0);
      await measure("audio-external-empty");
      await page.locator('button[aria-label="下一页资源"]').click();
      await page.waitForFunction(() => document.querySelectorAll(".mm-browser-page .mm-entry-row").length === 1);
      await measure("audio-external-next");
    }
    await page.locator('button[aria-label="返回播放器"]').focus();
    await page.keyboard.press("Enter");
    await page.waitForFunction(() => document.querySelector(".mm-browser-page") === null);
    assert.equal(await page.evaluate(() => {
      const api = window.multimediaVerification, metrics = api.metrics();
      return api.players.size === 1 && metrics.players[0].loads === window.catalogOriginalPlayer.loads &&
        api.players.get(api.runtime.module.snapshot().activeInstanceId).element === window.catalogOriginalElement &&
        metrics.leaseCount === 1 && Math.abs(metrics.players[0].currentTime - .5) < .2;
    }), true, `${mode}: keyboard return preserves the same source, player, lease and position`);
  }
  assert.deepEqual(evidence.errors, []);
  await page.evaluate(() => window.multimediaVerification.shutdown());
} catch (error) {
  evidence.failure = String(error.stack || error);
  throw error;
} finally {
  evidence.finishedAt = new Date().toISOString();
  await writeFile(resolve(output, "catalog-browser-results.json"), JSON.stringify(evidence, null, 2) + "\n");
  await browser?.close();
  await new Promise(done => server.close(done));
}
console.log(JSON.stringify({ cases: evidence.cases.length, errors: evidence.errors.length, output }));
