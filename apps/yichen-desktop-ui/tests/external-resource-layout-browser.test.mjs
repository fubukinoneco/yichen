import assert from "node:assert/strict";
import { createServer } from "node:http";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import test from "node:test";
import { build } from "esbuild";

const root = fileURLToPath(new URL("../../..", import.meta.url));
const output = resolve(root, ".validation/mainline-integration-20261026/external-resource-layout-browser");

test("external tables scroll the full requested page and large covers stay bounded after double click", { timeout: 120_000 }, async () => {
  await mkdir(output, { recursive: true });
  await build({ absWorkingDir: root, entryPoints: ["apps/yichen-desktop-ui/tests/browser/external-resource-layout-harness.tsx"],
    bundle: true, format: "esm", platform: "browser", outfile: resolve(output, "harness.js"), logLevel: "warning", loader: { ".woff2": "file", ".woff": "file" } });
  const server = createServer(async (request, response) => {
    try {
      const pathname = new URL(request.url, "http://127.0.0.1").pathname;
      if (pathname === "/") {
        response.setHeader("content-type", "text/html");
        response.end('<!doctype html><html><head><meta charset="utf-8"><link rel="icon" href="data:,"><link rel="stylesheet" href="/harness.css"></head><body style="margin:0;font-family:system-ui"><div id="root"></div><script type="module" src="/harness.js"></script></body></html>');
      } else if (/^\/[A-Za-z0-9_-]+\.(?:js|css|woff2?)$/u.test(pathname)) {
        response.setHeader("content-type", pathname.endsWith(".js") ? "text/javascript" : pathname.endsWith(".css") ? "text/css" : "font/woff2");
        response.end(await readFile(resolve(output, pathname.slice(1))));
      } else response.writeHead(404).end();
    } catch (error) { response.writeHead(500).end(String(error)); }
  });
  await new Promise(done => server.listen(0, "127.0.0.1", done));
  const packageRoot = process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT;
  const { chromium } = await import(packageRoot ? pathToFileURL(resolve(packageRoot, "index.mjs")).href : "playwright");
  let browser;
  try {
    browser = await chromium.launch({ headless: true, ...(process.env.YICHEN_BROWSER_EXECUTABLE_PATH ? { executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH } : {}) });
    const page = await browser.newPage();
    const errors = [];
    page.on("pageerror", error => errors.push(error.message));
    const largePng = await page.evaluate(() => {
      const canvas = document.createElement("canvas"); canvas.width = 2048; canvas.height = 2048;
      const context = canvas.getContext("2d"); context.fillStyle = "#367d80"; context.fillRect(0, 0, 2048, 2048);
      context.fillStyle = "#d94e67"; context.fillRect(512, 512, 1024, 1024);
      return canvas.toDataURL("image/png").split(",")[1];
    });
    await page.route("http://yichen-cover.localhost/**", route => route.fulfill({ status: 200, contentType: "image/png", body: Buffer.from(largePng, "base64") }));
    const results = [];
    for (const viewport of [{ width: 1366, height: 900 }, { width: 900, height: 650 }]) {
      await page.setViewportSize(viewport);
      for (const view of ["index", "overview", "database", "packages"]) {
        await page.goto(`http://127.0.0.1:${server.address().port}/?view=${view}`);
        if (view === "packages") {
          await page.getByRole("button", { name: "外部资源子模块", exact: true }).click();
          await page.locator(".external-panel__package-row").last().waitFor();
        }
        await page.getByText("Layout fixture 100", { exact: true }).waitFor();
        const scroller = page.locator(view === "index" || view === "packages" ? ".external-index__body" : ".resource-manager__overview");
        const metrics = await scroller.evaluate(element => ({ height: element.clientHeight, extent: element.scrollHeight,
          innerVerticalScrollers: [...element.querySelectorAll("*")].filter(child => {
            const style = getComputedStyle(child);
            return ["auto", "scroll"].includes(style.overflowY) && child.scrollHeight > child.clientHeight + 2;
          }).map(child => child.className) }));
        assert.ok(metrics.extent > metrics.height * 2, `${view}: the full page must remain tall`);
        assert.deepEqual(metrics.innerVerticalScrollers, [], `${view}: no compressed inner vertical table`);
        await scroller.evaluate(element => { element.scrollTop = element.scrollHeight; });
        const last = await page.getByText("Layout fixture 100", { exact: true }).boundingBox();
        assert.ok(last && last.y >= 0 && last.y + last.height <= viewport.height, `${view}: row 100 reachable by page scroll`);
        await page.screenshot({ path: resolve(output, `${view}-${viewport.width}-bottom.png`) });
        await scroller.evaluate(element => { element.scrollTop = 0; });
        if (view === "overview" || view === "packages") {
          await page.waitForFunction(() => [...document.images].some(image => image.naturalWidth === 2048));
          const before = await page.locator("img").first().boundingBox();
          assert.ok(before && before.width <= 64 && before.height <= 64, `${view}: declared cover bound`);
          if (view === "packages") {
            await page.locator(".external-panel__package-cover").first().dblclick();
            await page.waitForFunction(() => globalThis.externalResourceLayoutMetrics.uses === 1);
            const after = await page.locator("img").first().boundingBox();
            assert.equal(after.width, before.width);
            assert.equal(after.height, before.height);
          }
        }
        const calls = await page.evaluate(() => globalThis.externalResourceLayoutMetrics);
        assert.equal(calls.reads.filter(request => request.after_module_resource_id !== null).length, 0, "scrolling does not load beyond the explicit page");
        assert.ok(calls.reads.every(request => request.limit === 100));
        if (view !== "packages") assert.equal(calls.reads.length, 1);
        assert.deepEqual(calls.unexpectedCommands, []);
        results.push({ view, viewport, ...metrics, reads: calls.reads.length, useCalls: calls.uses });
      }
    }
    assert.deepEqual(errors, []);
    await writeFile(resolve(output, "result.json"), JSON.stringify({ results, errors, backend: "synthetic-readonly-runtime; use-prepare returns unsupported" }, null, 2));
  } finally {
    await browser?.close();
    await new Promise(done => server.close(done));
  }
});
