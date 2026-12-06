import assert from "node:assert/strict";
import { createServer } from "node:http";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import test from "node:test";
import { build } from "esbuild";

const root = fileURLToPath(new URL("../../..", import.meta.url));
const output = resolve(root, ".validation/mainline-integration-20261026/pixel-character-export-browser");

test("all real builtin frames and scoped custom images export without pixel loss or direct fetch", { timeout: 120_000 }, async () => {
  await mkdir(output, { recursive: true });
  await build({ absWorkingDir: root, entryPoints: ["apps/yichen-desktop-ui/tests/browser/pixel-character-export-harness.ts"],
    bundle: true, format: "esm", platform: "browser", outfile: resolve(output, "harness.js"), logLevel: "warning" });
  const server = createServer(async (request, response) => {
    try {
      const pathname = new URL(request.url, "http://127.0.0.1").pathname;
      if (pathname === "/") {
        response.setHeader("content-type", "text/html");
        response.end('<!doctype html><html><head><meta charset="utf-8"><link rel="icon" href="data:,"></head><body><main></main><script type="module" src="/harness.js"></script></body></html>');
      } else if (pathname === "/harness.js") {
        response.setHeader("content-type", "text/javascript");
        response.end(await readFile(resolve(output, "harness.js")));
      } else if (/^\/pixel-room\/v3\/characters\/frames\/\d{2}\/[a-z0-9-]+\.png$/u.test(pathname)) {
        response.setHeader("content-type", "image/png");
        response.end(await readFile(resolve(root, "apps/yichen-desktop-ui/public", pathname.slice(1))));
      } else response.writeHead(404).end();
    } catch (error) { response.writeHead(500).end(String(error)); }
  });
  await new Promise(done => server.listen(0, "127.0.0.1", done));
  const packageRoot = process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT;
  const { chromium } = await import(packageRoot ? pathToFileURL(resolve(packageRoot, "index.mjs")).href : "playwright");
  let browser;
  try {
    browser = await chromium.launch({ headless: true, ...(process.env.YICHEN_BROWSER_EXECUTABLE_PATH ? { executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH } : {}) });
    const page = await browser.newPage({ viewport: { width: 1100, height: 600 } });
    const errors = [];
    const requests = [];
    page.on("pageerror", error => errors.push(error.message));
    page.on("request", request => requests.push({ url: request.url(), type: request.resourceType() }));
    await page.goto(`http://127.0.0.1:${server.address().port}/`);
    await page.waitForFunction(() => globalThis.pixelCharacterExportHarness);
    await page.evaluate(() => { globalThis.fetch = () => { throw new Error("fixture.direct_fetch_forbidden"); }; });
    const result = await page.evaluate(() => globalThis.pixelCharacterExportHarness.run());
    assert.equal(result.builtins.length, 8);
    assert.ok(result.builtins.every(row => row.uniqueFrames > 0 && row.bytes < 12 * 1024 * 1024));
    assert.deepEqual(result.owned, { opens: 1, releases: 1, pendingImages: 0 });
    assert.deepEqual(errors, []);
    assert.equal(requests.filter(request => ["fetch", "xhr"].includes(request.type)).length, 0);
    await page.screenshot({ path: resolve(output, "exported-characters.png") });
    await writeFile(resolve(output, "result.json"), JSON.stringify({ ...result, requestCount: requests.length, errors }, null, 2));
  } finally {
    await browser?.close();
    await new Promise(done => server.close(done));
  }
});
