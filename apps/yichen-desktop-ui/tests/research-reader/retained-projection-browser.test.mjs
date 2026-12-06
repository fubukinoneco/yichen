import assert from "node:assert/strict";
import test from "node:test";
import { createServer } from "node:http";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { build } from "esbuild";

const root = fileURLToPath(new URL("../../../..", import.meta.url));
const output = resolve(root, process.env.YICHEN_EDUCATION_BROWSER_OUTPUT_DIR || ".validation/education-retained-projection-20261031-a01/browser");

test("retained desktop Activity accepts real branch and import clicks after full-page/media handoff", { timeout: 60_000 }, async () => {
  await mkdir(output, { recursive: true });
  await build({ absWorkingDir: root, entryPoints: { harness: "apps/yichen-desktop-ui/tests/research-reader/browser-harness.tsx" }, bundle: true, splitting: true,
    jsx: "automatic", format: "esm", platform: "browser", outdir: output, chunkNames: "chunks/[name]-[hash]", loader: { ".png": "dataurl" }, logLevel: "warning" });
  const server = createServer(async (request, response) => {
    try {
      const path = new URL(request.url, "http://127.0.0.1").pathname;
      if (path === "/") {
        response.setHeader("content-type", "text/html");
        response.end('<!doctype html><html><head><meta charset="utf-8"><link rel="icon" href="data:,"><link rel="stylesheet" href="/harness.css"><style>html,body,#app{width:100%;height:100%;margin:0}#app{overflow:hidden}</style></head><body><div id="app"></div><script type="module" src="/harness.js"></script></body></html>');
      } else if (/^\/(?:chunks\/)?[a-zA-Z0-9_-]+\.(?:js|css)$/u.test(path)) {
        response.setHeader("content-type", path.endsWith("css") ? "text/css" : "text/javascript");
        response.end(await readFile(resolve(output, path.slice(1))));
      } else response.writeHead(404).end();
    } catch (cause) { response.writeHead(500).end(String(cause)); }
  });
  await new Promise(done => server.listen(0, "127.0.0.1", done));
  const packageRoot = process.env.YICHEN_PLAYWRIGHT_PACKAGE_ROOT;
  const { chromium } = await import(packageRoot ? pathToFileURL(resolve(packageRoot, "index.mjs")).href : "playwright");
  const errors = [], requests = [];
  let browser, page;
  try {
    browser = await chromium.launch({ headless: true, ...(process.env.YICHEN_BROWSER_EXECUTABLE_PATH ? { executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH } : {}) });
    page = await browser.newPage({ viewport: { width: 1280, height: 800 } }); page.setDefaultTimeout(5_000);
    page.on("pageerror", error => errors.push(error.message)); page.on("request", request => requests.push(request.url()));
    const origin = `http://127.0.0.1:${server.address().port}`;
    await page.goto(origin);
    await page.getByRole("button", { name: "导入阅读包", exact: true }).waitFor();
    await page.evaluate(() => globalThis.researchReaderHarness.selectPackage("textbook"));
    await page.getByRole("button", { name: "导入阅读包", exact: true }).click();
    await page.getByRole("navigation", { name: "研究阅读视图" }).getByRole("button", { name: "视觉小说", exact: true }).click();
    await page.getByRole("button", { name: "继续主线", exact: true }).click();
    assert.equal(await page.locator(".rr-reader-position strong").innerText(), "选择研究路径");
    const retainedRoot = await page.locator(".research-reader-component").elementHandle();
    const firstBranch = page.locator(".rr-choices button").first();
    await firstBranch.waitFor();
    await page.evaluate(() => globalThis.researchReaderHarness.transferRetained("full_page"));
    // Opening media closes the education full-page projection, not its retained desktop instance.
    await page.evaluate(() => globalThis.researchReaderHarness.transferRetained("window"));
    const domRetained = await retainedRoot.evaluate(node => node.isConnected && node === document.querySelector(".research-reader-component"));
    assert.equal(domRetained, true, "the original Activity DOM must survive without a renderer remount");
    assert.equal(await page.locator("#app").getAttribute("data-window-host-effects"), "connected");
    assert.equal(await firstBranch.isEnabled(), true);
    await firstBranch.click();
    await page.waitForFunction(() => document.querySelector(".rr-reader-position strong")?.textContent === "一步一步数四盒");
    const beforeImport = await page.evaluate(() => globalThis.researchReaderHarness.metrics());
    await page.evaluate(() => globalThis.researchReaderHarness.cancelNextPicker());
    await page.getByRole("button", { name: "导入阅读包 JSON", exact: true }).click();
    await page.waitForFunction(previous => globalThis.researchReaderHarness.metrics().calls.filter(command => command === "plugin:dialog|open").length === previous + 1,
      beforeImport.calls.filter(command => command === "plugin:dialog|open").length);
    await page.waitForFunction(() => !globalThis.researchReaderHarness.snapshot().busy);
    const metrics = await page.evaluate(() => globalThis.researchReaderHarness.metrics());
    const state = await page.evaluate(() => globalThis.researchReaderHarness.snapshot());
    assert.equal(metrics.calls.filter(command => command === "plugin:dialog|open").length, beforeImport.calls.filter(command => command === "plugin:dialog|open").length + 1);
    assert.equal(metrics.calls.filter(command => command === "system_file_picker_register").length, beforeImport.calls.filter(command => command === "system_file_picker_register").length, "cancel does not register another file selection");
    assert.equal(state.session.sceneId, "branch_example"); assert.equal(state.busy, false); assert.equal(state.error, null);
    assert.deepEqual(metrics.calls.filter(command => /llm|workbench|beichen/u.test(command)), []);
    assert.deepEqual(errors, []); assert.deepEqual(requests.filter(url => url !== "data:," && new URL(url).origin !== origin), []);
    await writeFile(resolve(output, "evidence.json"), JSON.stringify({ domRetained, title: await page.locator(".rr-reader-position strong").innerText(), state: { sceneId: state.session.sceneId, busy: state.busy, error: state.error },
      pickerCallsBefore: beforeImport.calls.filter(command => command === "plugin:dialog|open").length, pickerCallsAfter: metrics.calls.filter(command => command === "plugin:dialog|open").length,
      metrics, nativeBackend: "isolated test IPC; no live Host/Guest or native receipt is claimed" }, null, 2));
  } catch (cause) {
    if (page) await writeFile(resolve(output, "failure.json"), JSON.stringify({ errors, html: await page.content(), state: await page.evaluate(() => globalThis.researchReaderHarness?.snapshot()).catch(() => null),
      metrics: await page.evaluate(() => globalThis.researchReaderHarness?.metrics()).catch(() => null) }, null, 2));
    throw cause;
  } finally { await browser?.close(); await new Promise(done => server.close(done)); }
});
